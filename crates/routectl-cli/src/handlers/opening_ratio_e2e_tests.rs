//! End-to-end learned opening ratios through `ingress_handle` and the
//! daemon-owned store: which stream endings teach the session and model
//! ratios, that a reload keeps them, what the usage row records about a
//! ratio opening, and that the window gate never reads them. Against the scripted loopback upstream in `opening_rig`; no test
//! touches a live port, config or DB.

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use routectl_core::schema::{ChunkChoice, ChunkDelta, UsageDelta};
use routectl_core::{ChatChunk, UpstreamMeta, UsageInputSource};
use routectl_router::{DispatchMeta, Router, estimate_request};
use serde_json::{Value, json};

use super::opening_rig::*;
use super::tests::RenderChunkFailsOnceAdapter;
use crate::handlers::opening_meter::OpeningMeter;
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::anthropic::context_anchor::ratio::{
    RATIO_SAMPLE_FLOOR_TOKENS, RatioSample, apply_ratio,
};
use crate::ingress::anthropic::context_anchor::{AnchorKey, RatioSnapshot, SettleOutcome};
use crate::ingress::{IngressAdapter, StreamRequestContext};
use crate::server::AppState;

const MODEL: &str = "claude-opus";

/// A conversation whose first user message is over the sample floor: more
/// than 4096 serialized bytes.
fn padded_messages(word: &str, turns: usize) -> Vec<Value> {
    let mut messages = vec![text("user", &format!("{word} ").repeat(1_500))];
    for turn in 0..turns {
        messages.push(text("assistant", &format!("answer {turn}")));
        messages.push(text("user", &format!("follow-up {turn}")));
    }
    messages
}

fn padded_body(word: &str, turns: usize) -> Value {
    body(&padded_messages(word, turns))
}

/// The raw total the meter learns and applies a ratio on, asserting the
/// fixture is past the sample floor.
fn raw_total(body: &Value) -> u64 {
    let total = estimate_request(&canonical(body)).total;
    assert!(
        total >= RATIO_SAMPLE_FLOOR_TOKENS,
        "premise: padded past the floor"
    );
    total
}

/// `permille` x the body's raw total, as a plain terminal input.
fn terminal_for(body: &Value, permille: u64) -> InputUsage {
    InputUsage::plain(raw_total(body) * permille / 1_000)
}

fn snapshot(state: &AppState) -> RatioSnapshot {
    let key = AnchorKey::new(SESSION, MODEL).expect("key within bounds");
    state.context_anchors.ratio_snapshot(Some(&key), MODEL)
}

const EMPTY: RatioSnapshot = RatioSnapshot {
    pair_permille: None,
    model_permille: None,
};

// ------------------------------------------------- which endings teach

/// Drive one turn through `ingress_handle` with `adapter`, reading the
/// response until its end, or until `hang_up_after` appears in the body
/// and the client drops the stream.
async fn drive<A: IngressAdapter + 'static>(
    state: &Arc<AppState>,
    adapter: A,
    body: &Value,
    hang_up_after: Option<&str>,
) -> String {
    let Some(marker) = hang_up_after else {
        let turn = send(state, adapter, session_headers(Some(SESSION)), body).await;
        assert_eq!(turn.status, StatusCode::OK, "turn failed: {}", turn.raw);
        return turn.raw;
    };
    let bytes = axum::body::Bytes::from(serde_json::to_vec(body).expect("body serializes"));
    let resp = super::ingress_handle(
        Arc::clone(state),
        session_headers(Some(SESSION)),
        None,
        Ok(bytes),
        adapter,
    )
    .await;
    let mut stream = resp.into_body().into_data_stream();
    let mut raw = String::new();
    while !raw.contains(marker) {
        let piece = futures::StreamExt::next(&mut stream)
            .await
            .expect("the marker arrives before the stream ends")
            .expect("body piece readable");
        raw.push_str(&String::from_utf8_lossy(&piece));
    }
    drop(stream);
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    raw
}

/// The script every ending row sends: terminal evidence for `body` at
/// 1.3x its raw total, then the row's own ending.
fn ending_script(body: &Value, ending: Ending) -> Script {
    let terminal = Some(terminal_for(body, 1_300));
    match ending {
        Ending::Completed => Script::sse(anthropic_stream(None, terminal)),
        // The terminal delta twice: the first, with its stop event renamed,
        // is the client's terminal usage and closes the client stream; the
        // render of the repeat is the call that fails.
        Ending::RenderFailure { .. } => Script::sse(
            anthropic_start(None)
                + &anthropic_content()
                + &anthropic_end(terminal).replace("event: message_stop", "event: ignored")
                + &anthropic_end(terminal),
        ),
        Ending::MidStreamError => Script::sse(
            anthropic_start(None)
                + &anthropic_content()
                + &anthropic_end(terminal).replace("event: message_stop", "event: ignored")
                + &anthropic_overloaded(),
        ),
        Ending::ClientHangUp => {
            let full = anthropic_stream(None, terminal);
            let stop = full.find("event: message_stop").expect("a stop event");
            let (head, tail) = full.split_at(stop);
            Script::split(head.to_string(), Duration::from_secs(1), tail.to_string())
        }
        Ending::NoTerminalEvidence => Script::sse(anthropic_stream(None, None)),
    }
}

/// The zero-based `render_chunk` call of the repeated terminal delta in
/// the render-failure script.
const RENDER_CALL_AFTER_TERMINAL: usize = 5;

#[derive(Debug, Clone, Copy)]
enum Ending {
    Completed,
    MidStreamError,
    ClientHangUp,
    RenderFailure { fail_at_call: usize },
    NoTerminalEvidence,
}

/// Run one ending on a fresh single-lane daemon; answer the ratios the
/// store holds afterwards and the client-visible body.
async fn run_ending(ending: Ending) -> (RatioSnapshot, String, u64, u64) {
    let upstream = Upstream::start().await;
    let body = padded_body("padding", 0);
    upstream.mount("/anth/v1/messages", "", ending_script(&body, ending));
    let state = anthropic_daemon(&upstream).await;
    let raw = match ending {
        Ending::RenderFailure { fail_at_call } => {
            let adapter = RenderChunkFailsOnceAdapter::new(AnthropicIngress, fail_at_call);
            drive(&state, adapter, &body, None).await
        }
        Ending::ClientHangUp => drive(&state, AnthropicIngress, &body, Some("message_delta")).await,
        _ => drive(&state, AnthropicIngress, &body, None).await,
    };
    let terminal = terminal_for(&body, 1_300).total();
    let learned = terminal * 1_000 / raw_total(&body);
    (snapshot(&state), raw, terminal, learned)
}

#[tokio::test]
async fn only_a_completed_turn_with_terminal_evidence_teaches_either_ratio() {
    // (case, ending, updates both tiers, terminal evidence reaches the
    // client)
    let rows = [
        ("completed", Ending::Completed, true, true),
        (
            "render wrapper, failure out of reach",
            Ending::RenderFailure {
                fail_at_call: usize::MAX,
            },
            true,
            true,
        ),
        ("mid-stream error", Ending::MidStreamError, false, true),
        ("client hang-up", Ending::ClientHangUp, false, true),
        (
            "render failure",
            Ending::RenderFailure {
                fail_at_call: RENDER_CALL_AFTER_TERMINAL,
            },
            false,
            true,
        ),
        (
            "no terminal evidence",
            Ending::NoTerminalEvidence,
            false,
            false,
        ),
    ];
    for (case, ending, updates, evidence) in rows {
        // Act
        let (after, raw, terminal, learned) = run_ending(ending).await;

        // Assert: premise -- every evidence row showed the client the
        // terminal input before its ending, so a settle on that path would
        // have had a sample to learn from.
        let shown = raw.contains(&format!("\"input_tokens\":{terminal}"));
        assert_eq!(shown, evidence, "{case}: premise: {raw}");
        if updates {
            assert_eq!(
                after,
                RatioSnapshot {
                    pair_permille: Some(learned),
                    model_permille: Some(learned),
                },
                "{case}"
            );
        } else {
            assert_eq!(after, EMPTY, "{case}: {raw}");
        }
    }
}

// ---------------------------------------------------------- the reload

#[tokio::test]
async fn a_reload_keeps_both_ratios_and_the_next_turn_opens_on_them() {
    // Arrange: openers omitted, so the fast path shows the selected opening.
    let upstream = Upstream::start().await;
    let first = padded_body("padding", 0);
    upstream.mount(
        "/anth/v1/messages",
        "",
        Script::sse(anthropic_stream(None, Some(terminal_for(&first, 1_400)))),
    );
    let lane_config = || {
        config(
            vec![("anth", anthropic_provider(upstream.base(), "/anth"))],
            &[("opus", "anth", "claude-opus-4-7")],
            &[(MODEL, &["opus"])],
        )
    };
    let (state, ledger) = ledger_daemon(build(lane_config()).await);
    send_as(
        &state,
        AnthropicIngress,
        session_headers(Some(SESSION)),
        &first,
        Some("turn-one"),
    )
    .await;
    let ratio = snapshot(&state)
        .pair_permille
        .expect("premise: the pair learned");

    // Act
    reload(&state, build(lane_config()).await);
    let grown = padded_body("padding", 1);
    let next = send_as(
        &state,
        AnthropicIngress,
        session_headers(Some(SESSION)),
        &grown,
        Some("turn-two"),
    )
    .await;
    let average = snapshot(&state)
        .model_permille
        .expect("premise: the model learned");
    let other = padded_body("rewrite", 0);
    let fresh = send_as(
        &state,
        AnthropicIngress,
        session_headers(Some("another-conversation")),
        &other,
        Some("turn-three"),
    )
    .await;

    // Assert
    let rows = ledger.rows(3).await;
    assert_eq!(rows[1].extra["opening_reason"], "generation_changed");
    assert_eq!(rows[1].extra["opening_source"], "session_ratio");
    assert_eq!(next.opening_input(), apply_ratio(raw_total(&grown), ratio));
    assert_eq!(rows[2].extra["opening_source"], "model_ratio");
    assert_eq!(
        fresh.opening_input(),
        apply_ratio(raw_total(&other), average)
    );
}

// ------------------------------------------------------- the usage row

/// Assert a learned-ratio row records what its opening applied: the raw
/// total of `body`, the admission-time `permille`, and the count the client
/// frame showed.
fn assert_ratio_row(case: &str, extra: &Value, body: &Value, permille: u64, turn: &Turn) {
    let raw = raw_total(body);
    assert_eq!(extra["opening_raw"], raw, "{case}: {extra}");
    assert_eq!(extra["opening_ratio_permille"], permille, "{case}: {extra}");
    assert_eq!(extra["opening_input"], turn.opening_input(), "{case}");
    assert_eq!(turn.opening_input(), apply_ratio(raw, permille), "{case}");
}

#[tokio::test]
async fn a_ratio_opening_records_the_raw_total_and_ratio_it_applied_and_no_other_row_does() {
    // Arrange: openers omitted, so every turn shows its selected opening.
    let upstream = Upstream::start().await;
    let first = padded_body("padding", 0);
    upstream.mount(
        "/anth/v1/messages",
        "",
        Script::sse(anthropic_stream(None, Some(terminal_for(&first, 1_400)))),
    );
    let (state, ledger) = ledger_daemon(
        build(config(
            vec![("anth", anthropic_provider(upstream.base(), "/anth"))],
            &[("opus", "anth", "claude-opus-4-7")],
            &[(MODEL, &["opus"])],
        ))
        .await,
    );
    let in_session = |body: &Value, id: &'static str| {
        let state = Arc::clone(&state);
        let body = body.clone();
        async move {
            send_as(
                &state,
                AnthropicIngress,
                session_headers(Some(SESSION)),
                &body,
                Some(id),
            )
            .await
        }
    };

    // Act: a cold turn, an anchored follow-up, a rewritten history in the
    // same session, then a new conversation on the same model.
    in_session(&first, "cold").await;
    let grown = padded_body("padding", 1);
    in_session(&grown, "anchored").await;
    let pair = snapshot(&state)
        .pair_permille
        .expect("premise: the pair learned");
    let rewritten = padded_body("rewrite", 2);
    let session_turn = in_session(&rewritten, "session-ratio").await;
    let average = snapshot(&state)
        .model_permille
        .expect("premise: the model learned");
    let other = padded_body("another", 0);
    let model_turn = send_as(
        &state,
        AnthropicIngress,
        session_headers(Some("another-conversation")),
        &other,
        Some("model-ratio"),
    )
    .await;

    // Assert
    let rows = ledger.rows(4).await;
    let sources: Vec<&Value> = rows.iter().map(|r| &r.extra["opening_source"]).collect();
    assert_eq!(
        sources,
        ["raw", "anchor", "session_ratio", "model_ratio"],
        "{rows:?}"
    );
    assert_ratio_row(
        "session_ratio",
        &rows[2].extra,
        &rewritten,
        pair,
        &session_turn,
    );
    assert_ratio_row("model_ratio", &rows[3].extra, &other, average, &model_turn);
    for row in &rows[..2] {
        for absent in ["opening_raw", "opening_ratio_permille"] {
            assert!(
                row.extra.get(absent).is_none(),
                "{absent} on a {} row: {}",
                row.extra["opening_source"],
                row.extra
            );
        }
        // Positive control: the row is a full opening row.
        assert!(row.extra.get("opening_input").is_some(), "{}", row.extra);
    }
}

// ------------------------------------------------- the upstream opener

#[tokio::test]
async fn a_fast_upstream_opener_wins_over_both_learned_ratios() {
    // Arrange: one completed turn teaches the pair ratio and the model
    // average; each later turn's upstream sends its own opening count.
    let upstream = Upstream::start().await;
    let first = padded_body("padding", 0);
    let rewritten = padded_body("rewrite", 2);
    let other = padded_body("another", 0);
    let opener = |input| Some(InputUsage::plain(input));
    for (marker, opening) in [("rewrite ", opener(9_111)), ("another ", opener(7_333))] {
        upstream.mount(
            "/anth/v1/messages",
            marker,
            Script::sse(anthropic_stream(opening, Some(InputUsage::plain(9_000)))),
        );
    }
    upstream.mount(
        "/anth/v1/messages",
        "",
        Script::sse(anthropic_stream(None, Some(terminal_for(&first, 1_400)))),
    );
    let (state, ledger) = ledger_daemon(
        build(config(
            vec![("anth", anthropic_provider(upstream.base(), "/anth"))],
            &[("opus", "anth", "claude-opus-4-7")],
            &[(MODEL, &["opus"])],
        ))
        .await,
    );
    send_as(
        &state,
        AnthropicIngress,
        session_headers(Some(SESSION)),
        &first,
        Some("teach"),
    )
    .await;
    assert_eq!(
        (
            state.context_anchors.pair_ratio_count(),
            state.context_anchors.model_ratio_count()
        ),
        (1, 1),
        "premise: both maps learned"
    );

    // (case, session, body, upstream opening count)
    let rows = [
        ("pair ratio", SESSION, &rewritten, 9_111_u64),
        ("model ratio", "another-conversation", &other, 7_333),
    ];
    for (i, (case, session, body, upstream_count)) in rows.into_iter().enumerate() {
        let key = AnchorKey::new(session, MODEL).expect("key within bounds");
        let ratios = state.context_anchors.ratio_snapshot(Some(&key), MODEL);
        let applied = ratios
            .pair_permille
            .or(ratios.model_permille)
            .expect("premise: a learned ratio applies");
        assert_eq!(
            ratios.pair_permille.is_some(),
            i == 0,
            "premise: {case} is the tier that applies: {ratios:?}"
        );
        assert_ne!(
            apply_ratio(raw_total(body), applied),
            upstream_count,
            "premise: {case} fixture separates the two"
        );

        // Act
        let turn = send_as(
            &state,
            AnthropicIngress,
            session_headers(Some(session)),
            body,
            Some(case),
        )
        .await;

        // Assert
        assert_eq!(turn.opening_input(), upstream_count, "{case}: {}", turn.raw);
        let row = &ledger.rows(2 + i as u64).await[1 + i];
        // The loopback upstream is an Anthropic-compatible endpoint, not the
        // first-party host, so its own opening is the unverified wire label.
        assert_eq!(
            row.extra["opening_source"], "upstream_wire_unverified",
            "{case}"
        );
        assert_eq!(row.extra["opening_reason"], "upstream_opener", "{case}");
        assert_eq!(row.extra["opening_input"], upstream_count, "{case}");
        for absent in ["opening_raw", "opening_ratio_permille"] {
            assert!(
                row.extra.get(absent).is_none(),
                "{case}: {absent}: {}",
                row.extra
            );
        }
    }
}

#[tokio::test]
async fn a_shown_opener_from_a_failed_attempt_is_corrected_and_never_learned() {
    // Arrange: lane a opens at once, then fails before content past the
    // grace; lane b opens and serves at once with a different count. Both
    // counts sit inside the model band, so either could be learned.
    let upstream = Upstream::start().await;
    let first = padded_body("padding", 0);
    let grown = padded_body("padding", 1);
    let raw1 = raw_total(&first);
    let failed = terminal_for(&first, 1_700);
    let winner = terminal_for(&first, 1_300);
    assert_ne!(
        failed.total(),
        winner.total(),
        "premise: fixture separates them"
    );
    upstream.mount(
        "/a/v1/messages",
        "follow-up",
        Script::sse(anthropic_stream(None, Some(winner))),
    );
    upstream.mount(
        "/a/v1/messages",
        "",
        Script::split(
            anthropic_start(Some(failed)),
            PAST_GRACE,
            anthropic_overloaded(),
        ),
    );
    upstream.mount(
        "/b/v1/messages",
        "",
        Script::sse(anthropic_stream(Some(winner), Some(winner))),
    );
    let lane_config = || {
        config(
            vec![
                ("a", anthropic_provider(upstream.base(), "/a")),
                ("b", anthropic_provider(upstream.base(), "/b")),
            ],
            &[
                ("opus-a", "a", "claude-opus-4-7"),
                ("opus-b", "b", "claude-opus-4-7"),
            ],
            &[(MODEL, &["opus-a", "opus-b"])],
        )
    };
    let (state, ledger) = ledger_daemon(build(lane_config()).await);

    // Act
    let turn = send_as(
        &state,
        AnthropicIngress,
        session_headers(Some(SESSION)),
        &first,
        Some("failed-over"),
    )
    .await;
    let row = ledger.only_row().await;
    let learned = snapshot(&state);

    // Assert: the client saw lane a's count, then lane b's at the end.
    assert_eq!(upstream.hits("/a/v1/messages"), 1);
    assert_eq!(upstream.hits("/b/v1/messages"), 1);
    assert_eq!(
        turn.opening(),
        &json!({
            "input_tokens": failed.input,
            "output_tokens": 0,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 0,
            "cache_creation": {
                "ephemeral_5m_input_tokens": 0,
                "ephemeral_1h_input_tokens": 0,
            },
        })
    );
    assert_eq!(turn.terminal_usage()["input_tokens"], winner.input);
    let extra = &row.extra;
    assert_eq!(extra["opening_provisional"], true);
    assert_eq!(extra["opening_source"], "upstream_wire_unverified");
    assert_eq!(extra["opening_input"], failed.total());
    assert_eq!(extra["terminal_input"], winner.total());
    let first_event = extra["opening_first_event_ms"].as_u64().expect("timed");
    assert!(first_event >= 2_500, "{extra}");
    assert_eq!(row.fallback_count, 1, "{row:?}");
    let (checks, findings) = response_check(&state);
    assert!(checks > 0, "premise: the response was checked");
    assert!(findings.is_empty(), "{findings:?}");
    // Only the serving terminal teaches the ratios.
    let permille = RatioSample::admit(raw1, winner.total())
        .expect("premise: an admitted sample")
        .permille();
    assert_eq!(
        learned,
        RatioSnapshot {
            pair_permille: Some(permille),
            model_permille: Some(permille),
        }
    );

    // Act: the next turn of the pair, after a reload so the anchor misses.
    reload(&state, build(lane_config()).await);
    let next = anthropic_turn(&state, &grown).await;

    // Assert
    assert_eq!(
        next.opening_input(),
        apply_ratio(raw_total(&grown), permille)
    );
}

// ------------------------------------------------------ the window gate

/// A chain of two Anthropic lanes on different upstream models; the first
/// has `window` tokens of context, the second no configured window. The
/// window gate is on.
fn gated_config(base: &str, window: u32) -> routectl_router::Config {
    let mut gated = config(
        vec![
            ("a", anthropic_provider(base, "/a")),
            ("b", anthropic_provider(base, "/b")),
        ],
        &[
            ("opus-a", "a", "claude-opus-4-7"),
            ("opus-b", "b", "claude-opus-4-6"),
        ],
        &[(MODEL, &["opus-a", "opus-b"])],
    );
    let first = gated.models.remove("opus-a").expect("first target");
    gated
        .models
        .insert("opus-a".into(), first.with_context_window(window));
    gated.window_gate.enabled = true;
    gated
}

/// A window that holds `body`'s raw total plus its output reserve and the
/// gate's headroom, but not 1.25x the raw total.
fn window_between(body: &Value) -> u32 {
    let raw = routectl_router::estimate_total_tokens(&canonical(body));
    let reserve = 256 + 1_024;
    u32::try_from(raw + raw / 4 + reserve).expect("fits")
}

/// Settle one turn of `body` through the meter alone (no `ingress_handle`,
/// so no calibration sample is recorded), teaching `permille`.
fn teach_through_the_meter(state: &AppState, body: &Value, permille: u64) -> SettleOutcome {
    let router = state.router.load_full();
    let req = canonical(body);
    let mut meter = OpeningMeter::admit(&state.context_anchors, &router, &req);
    let mut meta = DispatchMeta::for_alias(MODEL);
    meta.served_provider_kind = Some("anthropic-api".into());
    meta.served_model = Some("opus-a".into());
    meta.served_upstream = Some("claude-opus-4-7".into());
    meter.bind_served(&meta);
    let terminal = u32::try_from(estimate_request(&req).total * permille / 1_000).expect("fits");
    let finish = ChatChunk {
        choices: vec![ChunkChoice {
            index: 0,
            delta: ChunkDelta::default(),
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
        }],
        usage: Some(UsageDelta {
            prompt_tokens: Some(terminal),
            ..Default::default()
        }),
        upstream_meta: Some(UpstreamMeta::from_usage_input_source(
            UsageInputSource::ExplicitFinal,
        )),
        ..Default::default()
    };
    let candidate = OpeningMeter::terminal_candidate(&finish);
    let mut stream_state = AnthropicIngress.new_stream_state(&StreamRequestContext::default());
    let events = AnthropicIngress
        .render_chunk(finish, stream_state.as_mut())
        .expect("renders");
    meter.accept_rendered(candidate, &events);
    meter.settle_completed()
}

/// Give the first lane a 1.5x learned correction.
fn seed_first_lane_calibration(router: &Router) {
    for i in 0..12_u64 {
        router.record_calibration_sample(
            Some("anthropic-api"),
            Some("claude-opus-4-7"),
            Some(&format!("cohort-{}", i % 3)),
            1_000,
            1_500,
            std::time::SystemTime::now(),
        );
    }
}

/// Which target served one turn of `body` on a fresh gated daemon prepared
/// by `prepare`: the hits on each lane's path.
async fn served_target(body: &Value, prepare: impl FnOnce(&AppState)) -> (usize, usize) {
    let upstream = Upstream::start().await;
    for prefix in ["/a", "/b"] {
        upstream.mount(
            &format!("{prefix}/v1/messages"),
            "",
            Script::sse(anthropic_stream(None, Some(InputUsage::plain(5_000)))),
        );
    }
    let state = daemon(build(gated_config(upstream.base(), window_between(body))).await);
    prepare(&state);
    anthropic_turn(&state, body).await;
    (
        upstream.hits("/a/v1/messages"),
        upstream.hits("/b/v1/messages"),
    )
}

#[tokio::test]
async fn learned_ratios_never_record_calibration_evidence_or_move_the_window_gate() {
    // Arrange: a 1.6x ratio would overflow the first target's window if the
    // gate read it; the raw total fits.
    let body = padded_body("padding", 1);
    let teach = |state: &AppState| {
        let prior = padded_body("padding", 0);
        assert_eq!(
            teach_through_the_meter(state, &prior, 1_600),
            SettleOutcome::Published
        );
        let ratios = snapshot(state);
        assert!(
            ratios.pair_permille.is_some() && ratios.model_permille.is_some(),
            "premise: both maps filled: {ratios:?}"
        );
        assert!(
            state.router.load().calibration_lanes().is_empty(),
            "the meter recorded calibration evidence"
        );
    };

    // Act
    let empty = served_target(&body, |_| {}).await;
    let learned = served_target(&body, teach).await;
    let calibrated = served_target(&body, |state| {
        seed_first_lane_calibration(&state.router.load());
    })
    .await;

    // Assert: positive control -- a correction the gate does read moves the
    // turn to the second target.
    assert_eq!(empty, (1, 0));
    assert_eq!(learned, empty);
    assert_eq!(calibrated, (0, 1), "premise: the window sits between");
}
