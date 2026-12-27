//! `/status/problems` panel: what routectl itself got wrong since it started,
//! and the known limits of the provider formats it translates to. Read from
//! memory only and never part of the `/status` aggregate.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use serde::Serialize;

use super::vocabulary::codes;
use super::{Panel, StatusState, guard_panel, now_utc_rfc3339};
use crate::server::problems::{ModelNote, ProblemSnapshot, ProblemStore, Row};

/// Wire-shape version of the problems panel payload.
pub const SCHEMA_VERSION: u32 = 1;

/// The model of a request whose id the shipped price table does not list.
const CUSTOM_MODEL: &str = "custom model";

/// Read-only view of the problem list. The shared store is private, so a
/// panel can read it and has no way to add to it.
#[derive(Clone)]
pub struct ProblemsView {
    store: Arc<ProblemStore>,
}

impl ProblemsView {
    /// Wrap the daemon's list.
    pub const fn new(store: Arc<ProblemStore>) -> Self {
        Self { store }
    }

    fn snapshot(&self) -> ProblemSnapshot {
        self.store.snapshot()
    }
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct ProblemsPanel {
    /// The routectl version that made the list.
    version: &'static str,
    os: &'static str,
    arch: &'static str,
    /// When the list began, epoch milliseconds: the daemon's start.
    started_ms: i64,
    /// Newest first.
    problems: Vec<ProblemRow>,
    /// Newest first.
    known_limits: Vec<ProblemRow>,
    /// Rows given up for others since the start.
    kinds_dropped: u64,
    /// Bodies that could not be outlined since the start.
    outline_failures: u64,
}

#[derive(Debug, Clone, Serialize)]
struct ProblemRow {
    /// Stays the same for as long as the row exists.
    id: String,
    /// A closed token, e.g. `reply_unreadable`,
    /// `unexplained_change/request/missing` or `<lane>/<class>`.
    kind: String,
    /// The provider format; `None` when no provider was called.
    provider_format: Option<&'static str>,
    client_format: &'static str,
    streamed: bool,
    count: u64,
    first_seen_ms: i64,
    last_seen_ms: i64,
    /// The model the last request was handed to, by its public id or as
    /// `custom model`; `None` when it was handed to targets of more than one
    /// model, or to none.
    model: Option<&'static str>,
    /// Whether the last request was handed to targets of more than one model.
    /// A target that was only skipped does not count.
    fell_back: bool,
    /// The client program of the last request.
    harness: &'static str,
    /// Its version, for a known program.
    harness_version: Option<String>,
    /// Masked places of an unexplained change; empty for any other kind.
    paths: Vec<String>,
    /// The newest outline, which can be older than the last request.
    outline: Option<OutlineText>,
    /// Why the last request has no outline; `None` when it has one.
    no_outline: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
struct OutlineText {
    text: String,
    /// When the outlined request ended, epoch milliseconds.
    seen_ms: i64,
}

fn row_of(row: &Row) -> ProblemRow {
    let key = row.key;
    let kind = key.kind.token();
    let client_format = key.client_format.label();
    let (model, fell_back) = match row.model {
        ModelNote::Listed(id) => (Some(id), false),
        ModelNote::Custom => (Some(CUSTOM_MODEL), false),
        ModelNote::FellBack => (None, true),
        ModelNote::Unknown => (None, false),
    };
    ProblemRow {
        id: format!(
            "{kind}:{}:{client_format}:{}",
            key.provider_format.unwrap_or("none"),
            if key.streamed { "streamed" } else { "whole" },
        ),
        kind,
        provider_format: key.provider_format,
        client_format,
        streamed: key.streamed,
        count: row.count,
        first_seen_ms: row.first_seen_ms,
        last_seen_ms: row.last.epoch_ms,
        model,
        fell_back,
        harness: row.harness.as_str(),
        harness_version: row.version.map(|version| version.as_str().to_owned()),
        paths: row.paths.iter().map(|p| p.as_str().to_owned()).collect(),
        outline: row.outline.as_ref().map(|(outline, ended)| OutlineText {
            text: outline.as_str().to_owned(),
            seen_ms: ended.epoch_ms,
        }),
        no_outline: row.no_outline.map(|reason| reason.token()),
    }
}

fn panel_of(mut snapshot: ProblemSnapshot) -> ProblemsPanel {
    snapshot
        .rows
        .sort_by_key(|row| std::cmp::Reverse(row.last.at));
    let (known_limits, problems): (Vec<_>, Vec<_>) = snapshot
        .rows
        .iter()
        .partition(|row| row.key.kind.is_known_limit());
    let rows = |rows: Vec<&Row>| rows.into_iter().map(row_of).collect();
    ProblemsPanel {
        version: env!("CARGO_PKG_VERSION"),
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        started_ms: snapshot.started_ms,
        problems: rows(problems),
        known_limits: rows(known_limits),
        kinds_dropped: snapshot.kinds_dropped,
        outline_failures: snapshot.outline_failures,
    }
}

pub(super) async fn handler(State(state): State<Arc<StatusState>>) -> Json<Panel<ProblemsPanel>> {
    let view = state.problems.clone();
    let panel = guard_panel(
        &state.builder_capacity,
        SCHEMA_VERSION,
        codes::DB_UNAVAILABLE,
        move || Panel::available(SCHEMA_VERSION, now_utc_rfc3339(), panel_of(view.snapshot())),
    )
    .await;
    state.observability.problems.record(&panel);
    Json(panel)
}

#[cfg(test)]
#[path = "problems_fixture_tests.rs"]
pub(super) mod fixture;
#[cfg(test)]
#[path = "problems_tests.rs"]
mod tests;
