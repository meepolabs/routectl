//! A problem list with every state a row can be in, made by the real store
//! and panel, for the page's tests.

use std::time::{Duration, Instant};

use routectl_core::wire_check::outline_bodies::ordinary_session;
use routectl_core::wire_check::{
    IngressDialect, Leg, PathClass, RequestOutline, WirePath, WirePattern, outline,
};
use routectl_usage::Harness;
use serde_json::{Value, json};

use super::*;
use crate::handlers::status::panel_fixtures::FIXTURE_NOW_MS;
use crate::handlers::status::utc_rfc3339;
use crate::server::problems::{Ended, Found, HarnessVersion, NoOutline, ProblemKind, Sighting};

const MINUTE_MS: i64 = 60_000;

/// When the fixture's list began: 26 hours before the fixture instant.
pub const STARTED_MS: i64 = FIXTURE_NOW_MS - 26 * 60 * MINUTE_MS;

fn outlined(body: &Value, dialect: IngressDialect) -> Arc<RequestOutline> {
    let made = outline(body.to_string().as_bytes(), dialect);
    Arc::new(made.expect("the body has an outline"))
}

/// One Claude Code request, `minutes` before the fixture instant, that ended
/// with `kind` on `provider_format`.
fn sighting(
    minutes: i64,
    kind: ProblemKind,
    provider_format: Option<&'static str>,
    outline: Result<Arc<RequestOutline>, NoOutline>,
) -> Sighting {
    let ago = u64::try_from(minutes).expect("a past time");
    Sighting {
        ended: Ended {
            at: Instant::now() + Duration::from_secs((30 * 60 - ago) * 60),
            epoch_ms: FIXTURE_NOW_MS - minutes * MINUTE_MS,
        },
        client_format: IngressDialect::Anthropic,
        streamed: true,
        found: vec![Found {
            kind,
            provider_format,
            count: 1,
            paths: Vec::new(),
        }],
        model: ModelNote::Listed("claude-fable-5"),
        harness: Harness::ClaudeCode,
        version: HarnessVersion::parse("2.1.341"),
        outline,
    }
}

const fn limit(lane: &'static str, class: &'static str) -> ProblemKind {
    ProblemKind::KnownLimit { lane, class }
}

fn note_problems(store: &ProblemStore, session: &Arc<RequestOutline>) {
    let change = ProblemKind::UnexplainedChange {
        leg: Leg::Request,
        class: PathClass::Missing,
    };
    let paths = [
        WirePath::root()
            .child("messages")
            .index(4)
            .child("cache_control"),
        WirePath::root().child("metadata").child("owner"),
    ];
    for minutes in [180, 12] {
        let mut seen = sighting(
            minutes,
            change,
            Some("anthropic-api"),
            Ok(Arc::clone(session)),
        );
        seen.found[0].paths = paths.iter().map(WirePattern::from).collect();
        store.note_ended(seen);
    }
    store.note_ended(Sighting {
        model: ModelNote::FellBack,
        ..sighting(
            40,
            ProblemKind::ReplyUnreadable,
            Some("openai-compat"),
            Err(NoOutline::TooLarge),
        )
    });
    let not_rendered = |minutes, outline| Sighting {
        client_format: IngressDialect::Responses,
        harness: Harness::CodexCli,
        version: None,
        ..sighting(
            minutes,
            ProblemKind::ReplyNotRendered,
            Some("gemini"),
            outline,
        )
    };
    store.note_ended(not_rendered(90, Ok(Arc::clone(session))));
    store.note_ended(not_rendered(60, Err(NoOutline::TooLarge)));
    store.note_ended(Sighting {
        client_format: IngressDialect::Chat,
        streamed: false,
        model: ModelNote::Unknown,
        harness: Harness::Other,
        version: None,
        ..sighting(
            1500,
            ProblemKind::InternalError,
            None,
            Err(NoOutline::NotOutlined),
        )
    });
}

fn note_limits(store: &ProblemStore, session: &Arc<RequestOutline>) {
    let search = json!({"model": "a", "max_tokens": 64,
        "tools": [{"type": "web_search_20250305", "name": "web_search"}],
        "messages": [{"role": "user", "content": "hi"}]});
    let kind = limit("openai-compat", "non_custom_tool_unrepresentable");
    let search = outlined(&search, IngressDialect::Anthropic);
    for minutes in [300, 200, 5] {
        let outline = Ok(Arc::clone(&search));
        store.note_ended(sighting(minutes, kind, Some("openai-compat"), outline));
    }
    store.note_ended(Sighting {
        model: ModelNote::Custom,
        ..sighting(
            8,
            limit("gemini", "schema_keyword_unsupported"),
            Some("gemini"),
            Ok(Arc::clone(session)),
        )
    });
}

fn served(snapshot: ProblemSnapshot) -> Value {
    let panel = Panel::available(
        SCHEMA_VERSION,
        utc_rfc3339(FIXTURE_NOW_MS),
        panel_of(snapshot),
    );
    serde_json::to_value(panel).expect("the panel serializes")
}

/// The panel at the fixture instant: every problem, two known limits, a row
/// with no outline, one with an earlier outline, and both counters above 0.
pub fn populated_panel() -> Value {
    let store = ProblemStore::default();
    let session = outlined(&ordinary_session(), IngressDialect::Anthropic);
    note_problems(&store, &session);
    note_limits(&store, &session);
    let mut snapshot = store.snapshot();
    snapshot.started_ms = STARTED_MS;
    snapshot.kinds_dropped = 3;
    served(snapshot)
}

/// The panel of a daemon that has seen nothing.
pub fn empty_panel() -> Value {
    let mut snapshot = ProblemStore::default().snapshot();
    snapshot.started_ms = STARTED_MS;
    served(snapshot)
}
