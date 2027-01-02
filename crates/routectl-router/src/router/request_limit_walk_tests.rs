//! What a walk counts against each model's request limit: held back when
//! nothing was sent, let through when any account admitted the request, once
//! per request and model; and what a config reload does to those counts.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::FutureExt as _;
use futures::stream::BoxStream;
use routectl_core::{ChatChunk, ChatRequest, ChatResponse, Error, Provider, RefusalReason, Result};

use super::super::Router;
use super::super::scripted_provider_test_support::{content_chunk, ok_response};
use crate::config::Config;
use crate::request_limit::RequestLimitPlace;
use crate::resolved::ResolvedModel;
use crate::seat_pool::SeatTarget;

#[derive(Clone, Copy)]
enum Upstream {
    Answers,
    Fails,
    /// Declines the request before anything is sent.
    Refuses,
    /// Rejects its login, which cannot be renewed.
    RejectsLogin,
    /// Its login is due and cannot be renewed, so nothing is sent.
    DueLogin,
    /// Never answers.
    Hangs,
}

impl Upstream {
    async fn take(self) -> Result<()> {
        match self {
            Self::Answers => Ok(()),
            Self::Fails => Err(Error::upstream("up", 500, "down")),
            Self::Refuses => Err(Error::LocalRefusal {
                provider: "up".into(),
                detail: "odd".into(),
                reason: RefusalReason::Unrepresentable,
            }),
            Self::RejectsLogin => Err(Error::upstream("up", 401, "expired")),
            Self::DueLogin => Err(renewal_outage()),
            Self::Hangs => std::future::pending().await,
        }
    }
}

fn renewal_outage() -> Error {
    Error::StoredLogin("renewal outage".into())
}

#[async_trait::async_trait]
impl Provider for Upstream {
    fn id(&self) -> &'static str {
        "up"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(serde_json::json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("up", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        self.take().await.map(|()| ok_response())
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        use futures::StreamExt as _;
        self.take().await.map(|()| {
            let chunk = content_chunk();
            futures::stream::iter([Ok(chunk)]).boxed()
        })
    }
    async fn on_auth_failure(&self) -> Result<routectl_core::AuthRecovery> {
        Err(renewal_outage())
    }
    async fn count_tokens(&self, _: ChatRequest) -> Result<routectl_core::TokenCount> {
        self.take().await.map(|()| routectl_core::TokenCount {
            input_tokens: 1,
            ..Default::default()
        })
    }
}

/// A `[providers]` entry: its name, its own limit and its upstream.
type Entry = (&'static str, Option<u32>, Upstream);

/// The direct models `m0`, `m1`, ..., one on each of `entries`, and `chain`
/// as alias `a`.
fn direct(chain: &[&str], entries: &[Entry]) -> Router {
    let mut text = format!("[aliases]\na = {chain:?}\n");
    for entry in entries {
        text.push_str(&table(entry));
    }
    let models = entries
        .iter()
        .enumerate()
        .map(|(n, (name, _, upstream))| {
            ResolvedModel::new(
                format!("m{n}"),
                *name,
                Arc::new(*upstream),
                "claude-sonnet-4-5",
            )
        })
        .collect();
    installed(&text, models)
}

/// Model `m0` on pool `team` of `members`, which are tried in order.
fn pooled(pool_limit: Option<u32>, members: &[Entry]) -> Router {
    pooled_beside(pool_limit, members, &[])
}

/// [`pooled`], with the accounts of `unbuilt` as placeholders after them.
fn pooled_beside(pool_limit: Option<u32>, members: &[Entry], unbuilt: &[Entry]) -> Router {
    let entries = || members.iter().chain(unbuilt);
    let names: Vec<&str> = entries().map(|(name, ..)| *name).collect();
    let mut text = format!(
        "[aliases]\na = [\"m0\"]\n\
         [pools.team]\nmembers = {names:?}\nseat_selection = \"fill-first\"\n{}",
        limit_line(pool_limit)
    );
    for entry in entries() {
        text.push_str(&table(entry));
    }
    let placeholder = |name: &str| SeatTarget::placeholder(name.to_string(), None, false);
    let seats: Vec<SeatTarget> = members
        .iter()
        .map(|(name, _, up)| SeatTarget::new((*name).to_string(), Arc::new(*up), None, false))
        .chain(unbuilt.iter().map(|(name, ..)| placeholder(name)))
        .collect();
    let model = ResolvedModel::new("m0", "team", Arc::new(members[0].2), "claude-sonnet-4-5")
        .with_seats(Arc::from(seats));
    installed(&text, vec![model])
}

/// The direct model `m0` on entry `p`, which pool `team` claims.
fn direct_on_a_member(pool_limit: u32) -> Router {
    let up = Upstream::Answers;
    let text = format!(
        "[aliases]\na = [\"m0\"]\n[pools.team]\nmembers = [\"p\"]\nrpm_limit = {pool_limit}\n{}",
        table(&("p", None, up))
    );
    installed(
        &text,
        vec![ResolvedModel::new("m0", "p", Arc::new(up), "u")],
    )
}

fn limit_line(limit: Option<u32>) -> String {
    limit.map_or_else(String::new, |rpm| format!("rpm_limit = {rpm}\n"))
}

fn table((name, limit, _): &Entry) -> String {
    format!(
        "[providers.{name}]\nformat = \"anthropic-messages\"\nauth = \"x-api-key\"\n\
         base_url = \"https://api.anthropic.com\"\ncredential = \"literal:k\"\n{}",
        limit_line(*limit)
    )
}

fn installed(text: &str, models: Vec<ResolvedModel>) -> Router {
    let mut config: Config = toml::from_str(text).expect("the fixture config parses");
    config.retry.max_attempts = 1;
    let mut router = Router::new(Arc::new(config));
    let table: BTreeMap<_, _> = models
        .into_iter()
        .map(|model| (model.nickname.clone(), Arc::new(model)))
        .collect();
    let count = table.len();
    router.install_resolved_models(table);
    assert_eq!(router.resolved_models.len(), count, "every model installs");
    router
}

fn request() -> ChatRequest {
    ChatRequest {
        model: "a".into(),
        ..Default::default()
    }
}

/// `(model, held, let through)` of every model with a limit.
type Counts = Vec<(String, u32, u32)>;

fn counts(router: &Router) -> Counts {
    router
        .request_limits(Instant::now())
        .into_iter()
        .map(|limit| (limit.model, limit.held, limit.let_through))
        .collect()
}

fn expected(rows: &[(&str, u32, u32)]) -> Counts {
    rows.iter()
        .map(|(model, held, through)| ((*model).to_string(), *held, *through))
        .collect()
}

#[tokio::test]
async fn a_request_counts_once_per_model_by_how_it_ended() {
    use Upstream::{Answers, DueLogin, Fails, Refuses, RejectsLogin};
    let opened = |router: Router, key: &str| {
        assert!(
            router.force_open_breaker(key, Duration::from_hours(1)),
            "{key}"
        );
        router
    };
    let (zero, one) = (Some(0), Some(1));
    // A minute refills one request, so the counts of a limit of one are its
    // first request and the rest.
    type Row = (
        &'static str,
        Router,
        usize,
        &'static [(&'static str, u32, u32)],
    );
    let rows: Vec<Row> = vec![
        (
            "one model, nothing sent",
            direct(&["m0"], &[("p", zero, Answers)]),
            2,
            &[("m0", 2, 0)],
        ),
        (
            "one model over its limit",
            direct(&["m0"], &[("p", one, Answers)]),
            3,
            &[("m0", 2, 1)],
        ),
        (
            "a model that lets it through and fails",
            direct(&["m0"], &[("p", one, Fails)]),
            1,
            &[("m0", 0, 1)],
        ),
        (
            "a fallback that answers",
            direct(&["m0", "m1"], &[("p", zero, Answers), ("q", None, Answers)]),
            1,
            &[("m0", 0, 0)],
        ),
        (
            "a fallback that fails",
            direct(&["m0", "m1"], &[("p", zero, Answers), ("q", None, Fails)]),
            1,
            &[("m0", 0, 0)],
        ),
        (
            "a fallback that refuses it before sending",
            direct(&["m0", "m1"], &[("p", zero, Answers), ("q", None, Refuses)]),
            1,
            &[("m0", 1, 0)],
        ),
        (
            "a login rejected and not renewed, then a model that holds",
            direct(
                &["m0", "m1"],
                &[("p", Some(9), RejectsLogin), ("q", zero, Answers)],
            ),
            1,
            &[("m0", 0, 1), ("m1", 0, 0)],
        ),
        (
            "a login that could not be sent, then a model that holds",
            direct(
                &["m0", "m1"],
                &[("p", Some(9), DueLogin), ("q", zero, Answers)],
            ),
            1,
            &[("m0", 0, 1), ("m1", 1, 0)],
        ),
        (
            "two limited models, both holding",
            direct(&["m0", "m1"], &[("p", zero, Answers), ("q", zero, Answers)]),
            1,
            &[("m0", 1, 0), ("m1", 1, 0)],
        ),
        (
            "one model named twice, holding",
            direct(&["m0", "m0"], &[("p", zero, Answers)]),
            1,
            &[("m0", 1, 0)],
        ),
        (
            "one model named twice, let through once and then held",
            direct(&["m0", "m0"], &[("p", one, Refuses)]),
            1,
            &[("m0", 0, 1)],
        ),
        (
            "an open circuit",
            opened(direct(&["m0"], &[("p", Some(9), Answers)]), "m0"),
            1,
            &[("m0", 0, 0)],
        ),
        (
            "a pool whose first account holds and second lets through",
            pooled(None, &[("a", zero, Answers), ("b", None, Answers)]),
            1,
            &[("m0", 0, 1)],
        ),
        (
            "a pool whose two accounts both let through",
            pooled(Some(9), &[("a", None, Fails), ("b", None, Answers)]),
            1,
            &[("m0", 0, 1)],
        ),
        (
            "a pool whose every account holds",
            pooled(zero, &[("a", None, Answers), ("b", None, Answers)]),
            1,
            &[("m0", 1, 0)],
        ),
        (
            "a pool whose one account holds and other has an open circuit",
            opened(
                pooled(None, &[("a", zero, Answers), ("b", None, Answers)]),
                "m0#b",
            ),
            1,
            &[("m0", 1, 0)],
        ),
        (
            "a model without a limit",
            direct(&["m0"], &[("p", None, Answers)]),
            1,
            &[],
        ),
    ];
    for (name, router, requests, want) in rows {
        for _ in 0..requests {
            let _ = router.complete(request()).await;
        }

        assert_eq!(counts(&router), expected(want), "{name}");
    }
}

#[tokio::test]
async fn a_stream_counts_and_a_token_count_does_not() {
    let entries = [("p", Some(1), Upstream::Answers)];
    let streamed = direct(&["m0"], &entries);
    let counted = direct(&["m0"], &entries);

    let stream = [
        streamed.stream(request()).await.is_ok(),
        streamed.stream(request()).await.is_ok(),
    ];
    let count = [
        counted.count_tokens(request()).await.is_ok(),
        counted.count_tokens(request()).await.is_ok(),
    ];

    assert_eq!((stream, count), ([true, false], [true, false]), "premise");
    assert_eq!(counts(&streamed), expected(&[("m0", 1, 1)]));
    assert_eq!(counts(&counted), expected(&[("m0", 0, 0)]));
}

#[tokio::test]
async fn a_client_that_leaves_after_the_gate_was_let_through() {
    let router = direct(&["m0"], &[("p", Some(9), Upstream::Hangs)]);

    let left = router.complete(request()).now_or_never();

    assert!(left.is_none(), "premise: the provider never answered");
    assert_eq!(counts(&router), expected(&[("m0", 0, 1)]));
}

/// The outgoing router counted one request; the reload carries its state and,
/// unless abandoned, commits it.
#[tokio::test]
async fn a_committed_reload_clears_the_counts_only_when_a_limit_changed() {
    let up = Upstream::Answers;
    let one = |limit| [("p", limit, up)];
    let two = |a, b| [("a", a, up), ("b", b, up)];
    let (zero, five) = (Some(0), Some(5));
    let on = |limit| direct(&["m0"], &one(limit));
    let team = |members: &[Entry]| pooled(None, members);
    let only_a = [("a", zero, up)];
    // Whether the counts stay after a committed reload.
    let rows = vec![
        ("direct, same limit", on(zero), on(zero), true),
        ("direct, raised", on(zero), on(five), false),
        (
            "direct on a pool's member, the pool's limit raised",
            direct_on_a_member(0),
            direct_on_a_member(5),
            false,
        ),
        (
            "a pool's limit, same",
            pooled(zero, &two(None, None)),
            pooled(zero, &two(None, None)),
            true,
        ),
        (
            "a pool's limit, raised",
            pooled(zero, &two(None, None)),
            pooled(five, &two(None, None)),
            false,
        ),
        (
            "a member's own limit, same",
            team(&two(zero, zero)),
            team(&two(zero, zero)),
            true,
        ),
        (
            "a member's own limit, raised",
            team(&two(zero, zero)),
            team(&two(zero, five)),
            false,
        ),
        (
            "a limited member added",
            team(&only_a),
            team(&two(zero, five)),
            false,
        ),
        (
            "a limited member removed, another with the same limit left",
            team(&two(zero, zero)),
            team(&only_a),
            false,
        ),
        (
            "a member replaced by one with another limit",
            team(&two(zero, zero)),
            team(&[("a", zero, up), ("c", five, up)]),
            false,
        ),
        (
            "a member replaced by one with the same limit",
            team(&two(zero, zero)),
            team(&[("a", zero, up), ("c", zero, up)]),
            true,
        ),
        (
            "the members in another order",
            team(&two(zero, five)),
            team(&[("b", five, up), ("a", zero, up)]),
            true,
        ),
        (
            "a member without a limit added",
            team(&only_a),
            team(&two(zero, None)),
            true,
        ),
        (
            "a member without a limit removed",
            team(&two(zero, None)),
            team(&only_a),
            true,
        ),
        (
            "a limited member added that could not be built",
            team(&only_a),
            pooled_beside(None, &only_a, &[("b", five, up)]),
            true,
        ),
        (
            "a limited member built that could not be before",
            pooled_beside(None, &only_a, &[("b", five, up)]),
            team(&two(zero, five)),
            false,
        ),
    ];
    let mut wrong = Vec::new();
    for (name, old, mut new, stays) in rows {
        // Arrange
        let _ = old.complete(request()).await;
        let before = counts(&old);
        let counted: u32 = before.iter().map(|(_, held, through)| held + through).sum();
        assert_eq!(counted, 1, "{name}: premise");

        // Act
        new.carry_over_runtime_state_from(&old);
        let abandoned = counts(&old);
        new.commit_carried_state();

        // Assert
        assert_eq!(abandoned, before, "{name}: before the commit");
        let want = if stays {
            before
        } else {
            expected(&[("m0", 0, 0)])
        };
        if counts(&new) != want {
            wrong.push(name);
        }
    }
    assert!(wrong.is_empty(), "after the commit: {wrong:#?}");
}

#[tokio::test]
async fn a_second_commit_keeps_what_was_counted_since_the_first() {
    let on = |limit| direct(&["m0"], &[("p", Some(limit), Upstream::Answers)]);
    let (old, mut new) = (on(5), on(6));
    let _ = old.complete(request()).await;
    new.carry_over_runtime_state_from(&old);
    new.commit_carried_state();
    let _ = new.complete(request()).await;
    let since = counts(&new);

    new.commit_carried_state();

    assert_eq!(since, expected(&[("m0", 0, 1)]), "premise");
    assert_eq!(counts(&new), since);
}

#[test]
fn the_place_is_where_the_config_sets_the_limit_the_model_runs_under() {
    let up = Upstream::Answers;
    let entry = |name: &str| RequestLimitPlace::ProviderEntry(name.to_string());
    let team = || RequestLimitPlace::Pool("team".to_string());
    let rows = [
        (
            "a direct model",
            direct(&["m0"], &[("p", Some(3), up)]),
            entry("p"),
        ),
        (
            "a direct model on a pool's member",
            direct_on_a_member(3),
            team(),
        ),
        (
            "the pool's limit",
            pooled(Some(3), &[("a", None, up), ("b", None, up)]),
            team(),
        ),
        (
            "one member with its own limit",
            pooled(None, &[("a", None, up), ("b", Some(3), up)]),
            entry("b"),
        ),
        (
            "two members with their own limits",
            pooled(None, &[("a", Some(3), up), ("b", Some(3), up)]),
            RequestLimitPlace::Several,
        ),
        (
            "a member's own limit beside the pool's",
            pooled(Some(3), &[("a", None, up), ("b", Some(3), up)]),
            RequestLimitPlace::Several,
        ),
        (
            "every member's own limit over the pool's",
            pooled(Some(3), &[("a", Some(4), up)]),
            entry("a"),
        ),
    ];
    for (name, router, place) in rows {
        let limits = router.request_limits(Instant::now());

        let places: Vec<RequestLimitPlace> = limits.into_iter().map(|limit| limit.place).collect();
        assert_eq!(places, [place], "{name}");
    }
}
