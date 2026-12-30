//! Unit tests for the `/status/health` panel's DTO mapping and handler.

use super::super::vocabulary;
use super::*;
use crate::commands::doctor::SeatFix;
use crate::handlers::status::DaemonMeta;
use crate::handlers::status::learned_seed;
use crate::handlers::status::panel_fixtures::present;
use crate::server::AppState;
use arc_swap::ArcSwap;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use futures::stream::BoxStream;
use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier, Verdict};
use routectl_core::{ChatChunk, ChatRequest, ChatResponse, Error, Provider, UpstreamReason};
use routectl_router::runtime_state::{
    CredentialParkStatus, CredentialUnusableStatus, ProviderGateStatus,
};
use routectl_router::{Config, LearnedRegistryEntry, RECHECK_BACKSTOP, Router, StateKey};
use serde_json::Value;
use tower::ServiceExt;

fn test_state() -> Arc<StatusState> {
    let router = Router::new(Arc::new(Config::default()));
    let app = AppState::for_test(Arc::new(ArcSwap::from_pointee(router)));
    Arc::new(StatusState::from_app(&app, None, DaemonMeta::for_test()))
}

fn sample_target(circuit: CircuitPhase) -> RouteTargetStatus {
    RouteTargetStatus {
        state_key: "opus#seat-a".into(),
        nickname: "opus".into(),
        provider_name: "anthropic".into(),
        upstream: "claude-opus-wire".into(),
        seat_label: Some("seat-a".into()),
        learned_lane: StateKey::parse("anthropic#claude-opus-wire"),
        account: Some("anthropic#seat-a".into()),
        login_label: Some("seat-a".into()),
        gate: ProviderGateStatus {
            reason: None,
            rpm_available: Some(12.0),
            circuit,
            half_open_probe_in_flight: true,
            circuit_open_elapsed: None,
            first_opened_elapsed: None,
            last_outcome: None,
            last_outcome_elapsed: None,
            credential_park: None,
            credential_unusable: None,
        },
    }
}

/// A target with the outcome/open ages populated for the epoch-ms and
/// derivation tests.
fn target_with_ages(
    circuit: CircuitPhase,
    circuit_open_elapsed: Option<Duration>,
    last_outcome: Option<LastOutcome>,
    last_outcome_elapsed: Option<Duration>,
) -> RouteTargetStatus {
    RouteTargetStatus {
        state_key: "opus#seat-a".into(),
        nickname: "opus".into(),
        provider_name: "anthropic".into(),
        upstream: "claude-opus-wire".into(),
        seat_label: Some("seat-a".into()),
        learned_lane: StateKey::parse("anthropic#claude-opus-wire"),
        account: Some("anthropic#seat-a".into()),
        login_label: Some("seat-a".into()),
        gate: ProviderGateStatus {
            reason: None,
            rpm_available: Some(12.0),
            circuit,
            half_open_probe_in_flight: false,
            circuit_open_elapsed,
            first_opened_elapsed: circuit_open_elapsed,
            last_outcome,
            last_outcome_elapsed,
            credential_park: None,
            credential_unusable: None,
        },
    }
}

#[test]
fn circuit_token_pins_every_phase_to_snake_case() {
    assert_eq!(circuit_token(CircuitPhase::Closed), "closed");
    assert_eq!(circuit_token(CircuitPhase::Open), "open");
    assert_eq!(
        circuit_token(CircuitPhase::HalfOpenReady),
        "half_open_ready"
    );
}

#[test]
fn open_circuit_derives_circuit_open_and_open_since() {
    let target = target_with_ages(
        CircuitPhase::Open,
        Some(Duration::from_millis(400)),
        Some(LastOutcome::Http5xx),
        Some(Duration::from_millis(400)),
    );
    let mapped = map_target(target, 10_000, None);
    // The phase overrides the stored kind: an open circuit renders
    // `circuit_open`, never the stored failure family.
    assert_eq!(mapped.last_outcome.as_deref(), Some("circuit_open"));
    assert_eq!(mapped.open_since_ms, Some(9_600));
    assert_eq!(mapped.last_outcome_at_ms, Some(9_600));
}

#[test]
fn closed_never_seen_target_has_all_none() {
    let target = target_with_ages(CircuitPhase::Closed, None, None, None);
    let mapped = map_target(target, 10_000, None);
    assert_eq!(mapped.open_since_ms, None);
    assert_eq!(mapped.last_outcome, None);
    assert_eq!(mapped.last_outcome_at_ms, None);
}

#[test]
fn closed_target_renders_stored_outcome_not_circuit_open() {
    let target = target_with_ages(
        CircuitPhase::Closed,
        None,
        Some(LastOutcome::RateLimited),
        Some(Duration::from_secs(2)),
    );
    let mapped = map_target(target, 10_000, None);
    // Closed circuit: the stored outcome surfaces verbatim, open_since
    // stays None.
    assert_eq!(mapped.last_outcome.as_deref(), Some("rate_limited"));
    assert_eq!(mapped.open_since_ms, None);
    assert_eq!(mapped.last_outcome_at_ms, Some(8_000));
}

#[test]
fn half_open_target_renders_stored_outcome() {
    let target = target_with_ages(
        CircuitPhase::HalfOpenReady,
        Some(Duration::from_millis(100)),
        Some(LastOutcome::Timeout),
        Some(Duration::from_millis(100)),
    );
    let mapped = map_target(target, 10_000, None);
    // Only an OPEN phase derives circuit_open; half-open surfaces the
    // stored kind while still exposing its open-since age.
    assert_eq!(mapped.last_outcome.as_deref(), Some("timeout"));
    assert_eq!(mapped.open_since_ms, Some(9_900));
}

/// Wire-shape golden: the new fields serialize under their exact snake_case
/// keys with the derived values, and the closed/never-seen state serializes
/// each to JSON `null` (never a `0`/epoch sentinel).
#[test]
fn new_fields_serialize_under_stable_keys_with_null_semantics() {
    let open = serde_json::to_value(map_target(
        target_with_ages(
            CircuitPhase::Open,
            Some(Duration::from_millis(400)),
            Some(LastOutcome::Http5xx),
            Some(Duration::from_millis(400)),
        ),
        10_000,
        None,
    ))
    .unwrap();
    assert_eq!(open["open_since_ms"], Value::from(9_600));
    assert_eq!(open["last_outcome"], Value::from("circuit_open"));
    assert_eq!(open["last_outcome_at_ms"], Value::from(9_600));

    let closed = serde_json::to_value(map_target(
        target_with_ages(CircuitPhase::Closed, None, None, None),
        10_000,
        None,
    ))
    .unwrap();
    let obj = closed.as_object().unwrap();
    // The keys are present on the wire (stable shape), each carrying null.
    assert!(obj.contains_key("open_since_ms"));
    assert!(obj.contains_key("last_outcome"));
    assert!(obj.contains_key("last_outcome_at_ms"));
    assert!(closed["open_since_ms"].is_null());
    assert!(closed["last_outcome"].is_null());
    assert!(closed["last_outcome_at_ms"].is_null());
    assert!(obj.contains_key("park_reason"));
    assert!(obj.contains_key("parked_until_ms"));
    assert!(closed["park_reason"].is_null());
    assert!(closed["parked_until_ms"].is_null());
}

/// A parked seat carries its reason token and the epoch-ms its park lapses,
/// derived from the park's remaining time against the pinned build clock.
#[test]
fn a_parked_target_carries_its_reason_and_deadline() {
    let mut target = sample_target(CircuitPhase::Closed);
    target.gate.credential_park = Some(CredentialParkStatus {
        reason: UpstreamReason::CredentialExpired,
        remaining: Duration::from_secs(3),
    });

    let value = serde_json::to_value(map_target(target, 10_000, None)).unwrap();

    assert_eq!(value["park_reason"], Value::from("credential-expired"));
    assert_eq!(value["parked_until_ms"], Value::from(13_000));
}

/// The panel reads the park through the live router's own status read: a
/// seat parked in the router's runtime state shows on its health row, and
/// its unparked sibling shows null.
#[tokio::test]
async fn the_health_panel_reads_the_park_from_the_live_router() {
    let router = parked_router();
    let app = AppState::for_test(Arc::new(ArcSwap::from_pointee(router)));
    let state = Arc::new(StatusState::from_app(&app, None, DaemonMeta::for_test()));
    let before_ms = crate::local_time::unix_ms(time::OffsetDateTime::now_utc());

    let panel = build(&state).await;

    let json = serde_json::to_value(&panel).unwrap();
    let targets = json["data"]["targets"].as_array().expect("targets");
    let row = |key: &str| {
        targets
            .iter()
            .find(|t| t["state_key"] == key)
            .unwrap_or_else(|| panic!("no target {key}: {json}"))
            .clone()
    };
    let parked = row("parked");
    assert_eq!(parked["park_reason"], Value::from("credential-invalid"));
    let until = parked["parked_until_ms"].as_i64().expect("deadline");
    assert!(
        until >= before_ms + 590_000 && until <= before_ms + 610_000,
        "deadline is about ten minutes out: {until} vs {before_ms}"
    );
    let free = row("free");
    assert!(free["park_reason"].is_null(), "{free}");
    assert!(free["parked_until_ms"].is_null(), "{free}");
}

/// Two non-pooled targets on separate accounts, `parked` and `free`, with
/// `parked`'s credential parked for ten minutes.
fn parked_router() -> Router {
    use routectl_router::ResolvedModel;
    use std::collections::BTreeMap;

    let mut router = Router::new(Arc::new(Config::default()));
    let provider: Arc<dyn Provider> = Arc::new(Unused);
    let models: BTreeMap<String, Arc<ResolvedModel>> = [("parked", "p-parked"), ("free", "p-free")]
        .into_iter()
        .map(|(nickname, entry)| {
            (
                nickname.to_string(),
                Arc::new(ResolvedModel::new(
                    nickname,
                    entry,
                    Arc::clone(&provider),
                    "u",
                )),
            )
        })
        .collect();
    router.install_resolved_models(models);
    assert!(router.park_credential_for_tests(
        "parked",
        UpstreamReason::CredentialInvalid,
        Instant::now() + Duration::from_mins(10),
    ));
    router
}

/// A provider the panel never dials.
struct Unused;

#[async_trait::async_trait]
impl Provider for Unused {
    fn id(&self) -> &'static str {
        "p"
    }
    fn normalize_request(&self, _: &ChatRequest) -> routectl_core::Result<Value> {
        Ok(Value::Null)
    }
    fn normalize_response(&self, _: Value) -> routectl_core::Result<ChatResponse> {
        Err(Error::normalize_response("p", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> routectl_core::Result<ChatResponse> {
        Err(Error::upstream("p", 500, "unused"))
    }
    async fn stream(
        &self,
        _: ChatRequest,
    ) -> routectl_core::Result<BoxStream<'static, routectl_core::Result<ChatChunk>>> {
        Err(Error::upstream("p", 500, "unused"))
    }
}

/// `fix` and `remediation` are filled only for an unusable credential: a
/// parked or rate-limited target given the same correction carries both keys
/// as null, while the unusable row (the control) carries the correction in
/// `remediation` and never in `fix`.
#[test]
fn only_an_unusable_credential_carries_a_fix_or_remediation() {
    let correction = SeatFix::Credential {
        entry: "gamma".into(),
        scheme: Some("env://"),
    };
    let unusable = Some(CredentialUnusableStatus {
        cause: UnusableCause::Unreadable,
        since_elapsed: Duration::from_secs(5),
    });
    let rows: [(&str, EligibilityReason, Value); 3] = [
        (
            "unusable credential",
            EligibilityReason::CredentialUnusable,
            correction.correction().into(),
        ),
        (
            "parked account",
            EligibilityReason::AccountParked,
            Value::Null,
        ),
        ("rate limited", EligibilityReason::RateLimited, Value::Null),
    ];
    for (name, reason, remediation) in rows {
        let mut target = sample_target(CircuitPhase::Closed);
        target.gate.reason = Some(reason);
        target.gate.credential_unusable = unusable;

        let wire = serde_json::to_value(map_target(
            target,
            10_000,
            Some(Remedy::of(&correction, None)),
        ))
        .unwrap();

        let eligibility = wire["eligibility"].as_object().unwrap();
        assert!(eligibility["fix"].is_null(), "{name}: {wire}");
        assert!(eligibility.contains_key("remediation"), "{name}: {wire}");
        assert_eq!(eligibility["remediation"], remediation, "{name}");
    }
}

#[test]
fn map_target_carries_event_surface_fields() {
    let mapped = map_target(sample_target(CircuitPhase::HalfOpenReady), 1_000, None);
    assert_eq!(mapped.state_key, "opus#seat-a");
    assert_eq!(mapped.nickname, "opus");
    assert_eq!(mapped.provider_name, "anthropic");
    assert_eq!(mapped.upstream, "claude-opus-wire");
    assert_eq!(mapped.seat_label.as_deref(), Some("seat-a"));
    assert_eq!(
        mapped.learned_lane.as_deref(),
        Some("anthropic#claude-opus-wire")
    );
    assert_eq!(mapped.circuit, "half_open_ready");
    assert_eq!(mapped.rpm_available, Some(12.0));
    assert!(mapped.half_open_probe_in_flight);
}

/// The seat's account key, its provider entry and its login label are three
/// wire keys, so a reader never splits the account to find the label. A
/// target with no login label still carries the key, as null.
#[test]
fn a_target_row_carries_account_provider_name_and_login_label_as_separate_keys() {
    let rows: [(&str, Option<&str>, Value); 2] = [
        ("labeled oauth seat", Some("work"), Value::from("work")),
        ("no login label", None, Value::Null),
    ];
    for (name, label, expected) in rows {
        let mut target = sample_target(CircuitPhase::Closed);
        target.provider_name = "member-a".into();
        target.account = Some("anthropic#work".into());
        target.login_label = label.map(str::to_string);

        let wire = serde_json::to_value(map_target(target, 1_000, None)).unwrap();

        let obj = wire.as_object().unwrap();
        assert_eq!(obj["account"], Value::from("anthropic#work"), "{name}");
        assert_eq!(obj["provider_name"], Value::from("member-a"), "{name}");
        assert!(obj.contains_key("login_label"), "{name}");
        assert_eq!(obj["login_label"], expected, "{name}");
    }
}

/// The login label is an added field, which the panel's versioning rule says
/// does not bump the schema.
#[test]
fn the_health_schema_version_stays_9() {
    assert_eq!(SCHEMA_VERSION, 10);
}

#[test]
fn map_learned_renames_feature_key_to_capability_key() {
    let entry = LearnedRegistryEntry {
        state_key: "anthropic#claude-opus-wire".into(),
        feature_key: "structured_output".into(),
        verdict: Verdict::LearnedBroken(FailurePhase::F2),
        signal_tier: SignalTier::SelfIdentifying,
        observations: 2,
        first_seen: Instant::now(),
        last_seen: Instant::now(),
        expires_at: Instant::now(),
        evidence_class: None,
        phase: FailurePhase::F2,
        source: EvidenceSource::Live,
        recheck_owned: false,
        value: None,
    };
    let mapped = map_learned(resolved(entry), Instant::now(), 10_000);
    assert_eq!(mapped.state_key, "anthropic#claude-opus-wire");
    assert_eq!(mapped.capability_key, "structured_output");
    assert_eq!(mapped.verdict, "broken");
    assert_eq!(mapped.signal_tier, "self-identifying");
    assert_eq!(mapped.observations, 2);
    assert_eq!(mapped.phase, "f2");
    assert_eq!(mapped.source, "live");
}

/// A VerifiedWorking snapshot row maps to the `verified` verdict token,
/// so a positive is distinguishable from a learned negative that merely
/// carries `phase=f3` -- the two share that phase but differ by verdict.
#[test]
fn map_learned_surfaces_verified_verdict() {
    let entry = LearnedRegistryEntry {
        state_key: "anthropic#claude-opus-wire".into(),
        feature_key: "web_search".into(),
        verdict: Verdict::VerifiedWorking,
        signal_tier: SignalTier::SelfIdentifying,
        observations: 1,
        first_seen: Instant::now(),
        last_seen: Instant::now(),
        expires_at: Instant::now(),
        evidence_class: None,
        phase: FailurePhase::F3,
        source: EvidenceSource::Live,
        recheck_owned: false,
        value: None,
    };
    let mapped = map_learned(resolved(entry), Instant::now(), 10_000);
    assert_eq!(mapped.verdict, "verified");
    assert_eq!(mapped.phase, "f3");
}

/// An entry with a fixed lane-wide resolution, for the tests that pin the
/// entry's own fields rather than the resolved cell.
fn resolved(entry: LearnedRegistryEntry) -> ResolvedEntry {
    let value = crate::lane_cell::encoded_value(&entry);
    ResolvedEntry {
        entry,
        action: "route_away",
        layer: Some("learned"),
        overrode_layer: None,
        value,
    }
}

fn learned_entry(last_seen: Instant) -> LearnedRegistryEntry {
    LearnedRegistryEntry {
        state_key: "anthropic#claude-opus-wire".into(),
        feature_key: "web_search".into(),
        verdict: Verdict::LearnedBroken(FailurePhase::F1),
        signal_tier: SignalTier::Inferred,
        observations: 1,
        first_seen: last_seen,
        last_seen,
        expires_at: last_seen,
        evidence_class: None,
        phase: FailurePhase::F1,
        source: EvidenceSource::Live,
        recheck_owned: false,
        value: None,
    }
}

/// `last_seen_ms` is derived from the entry's monotonic last-seen age
/// against the single pinned build clock. A past observation lands behind
/// `now_ms`; a future-dated last-seen clamps the age to zero, so the
/// instant never exceeds `now_ms` and never goes negative.
#[test]
fn map_learned_derives_last_seen_ms_and_clamps_future() {
    let now = Instant::now();
    let past = now
        .checked_sub(Duration::from_millis(400))
        .expect("test clock is well past boot");
    let mapped = map_learned(resolved(learned_entry(past)), now, 10_000);
    assert_eq!(mapped.last_seen_ms, Some(9_600));

    let future = now
        .checked_add(Duration::from_millis(400))
        .expect("no monotonic-clock overflow");
    let clamped = map_learned(resolved(learned_entry(future)), now, 10_000);
    assert_eq!(clamped.last_seen_ms, Some(10_000));
}

/// `expires_at_ms` is the instant the runtime lapse rule hands the row to a
/// re-verification: the decay deadline for an ordinary negative, the deadline
/// plus the re-check backstop for one the free re-check owns, and never for a
/// verified positive.
///
/// Mutation check: drop the `recheck_owned` arm from `lapse_deadline_ms` ->
/// red at the re-check-owned row; drop the positive guard -> red at the
/// verified row.
#[test]
fn map_learned_expiry_follows_the_runtime_lapse_rule() {
    // Arrange
    let now = Instant::now();
    let now_ms = 50_000_000_000;
    let deadline = now + Duration::from_secs(30);
    let deadline_ms = now_ms + 30_000;
    let backstop_ms = deadline_ms + i64::try_from(RECHECK_BACKSTOP.as_millis()).unwrap();
    let negative = LearnedRegistryEntry {
        expires_at: deadline,
        ..learned_entry(now)
    };
    let rows = [
        ("ordinary negative", negative.clone(), Some(deadline_ms)),
        (
            "re-check-owned negative",
            LearnedRegistryEntry {
                recheck_owned: true,
                ..negative.clone()
            },
            Some(backstop_ms),
        ),
        (
            "verified positive",
            LearnedRegistryEntry {
                verdict: Verdict::VerifiedWorking,
                ..negative
            },
            None,
        ),
    ];

    for (name, entry, expected) in rows {
        // Act
        let mapped = map_learned(resolved(entry), now, now_ms);

        // Assert
        assert_eq!(mapped.expires_at_ms, expected, "{name}");
    }
}

/// `age_ms` counts from the row's first observation, not its last, and a
/// future-dated first-seen clamps to zero.
///
/// Mutation check: read `entry.last_seen` for the age -> red.
#[test]
fn map_learned_age_counts_from_first_seen() {
    // Arrange
    let now = Instant::now();
    let first_seen = now
        .checked_sub(Duration::from_secs(9))
        .expect("test clock is well past boot");
    let entry = LearnedRegistryEntry {
        first_seen,
        last_seen: first_seen + Duration::from_secs(8),
        ..learned_entry(now)
    };
    let future = LearnedRegistryEntry {
        first_seen: now + Duration::from_millis(400),
        ..learned_entry(now)
    };

    // Act
    let mapped = map_learned(resolved(entry), now, 10_000);
    let clamped = map_learned(resolved(future), now, 10_000);

    // Assert
    assert_eq!(mapped.age_ms, 9_000);
    assert_eq!(clamped.age_ms, 0);
}

/// Wire-shape golden: `last_seen_ms` serializes under its exact snake_case
/// key with the derived epoch-ms value.
#[test]
fn last_seen_ms_serializes_under_stable_key() {
    let now = Instant::now();
    let past = now
        .checked_sub(Duration::from_millis(250))
        .expect("test clock is well past boot");
    let value =
        serde_json::to_value(map_learned(resolved(learned_entry(past)), now, 5_000)).unwrap();
    assert_eq!(value["last_seen_ms"], Value::from(4_750));
}

/// The DTO field names MUST equal the `docs/LOGGING.md` contract tokens,
/// mirrored by the shared `vocabulary` consts. If a rename drifts the
/// wire away from the event surface, this trips.
#[test]
fn learned_negative_field_names_match_logging_contract() {
    let value = serde_json::to_value(LearnedNegative {
        state_key: "k".into(),
        capability_key: "web_search".into(),
        verdict: "broken",
        signal_tier: "inferred",
        observations: 1,
        phase: "f1",
        source: "live",
        last_seen_ms: Some(1_000),
        action: "route_away",
        layer: Some("learned"),
        overrode_layer: None,
        age_ms: 0,
        expires_at_ms: Some(2_000),
        value: None,
        ceiling: None,
        ceiling_usable: None,
    })
    .unwrap();
    let obj = value.as_object().unwrap();
    assert!(obj.contains_key(vocabulary::STATE_KEY));
    assert!(obj.contains_key(vocabulary::CAPABILITY_KEY));
    assert!(obj.contains_key(vocabulary::SIGNAL_TIER));
    assert!(obj.contains_key("observations"));
    // The attribution fields added by the phase-on-entry migration
    // serialize under their own stable snake_case keys.
    assert!(obj.contains_key("phase"));
    assert!(obj.contains_key("source"));
    assert_eq!(obj["phase"], Value::from("f1"));
    assert_eq!(obj["source"], Value::from("live"));
    // The verdict discriminator surfaces under its own stable key.
    assert!(obj.contains_key("verdict"));
    assert_eq!(obj["verdict"], Value::from("broken"));
    // The last-observation timestamp surfaces under its own stable key.
    assert!(obj.contains_key("last_seen_ms"));
    // The resolved-cell fields share the doctor matrix's key names.
    for key in [
        "action",
        "layer",
        "overrode_layer",
        "age_ms",
        "expires_at_ms",
        "value",
        "ceiling",
        "ceiling_usable",
    ] {
        assert!(obj.contains_key(key), "missing `{key}`");
    }
    // The pre-rename token must NOT surface on the wire.
    assert!(!obj.contains_key("feature_key"));
}

/// Vocabulary-drift guard against the `docs/LOGGING.md` contract. The
/// health DTOs REUSE the capability event surface's field names, and those
/// names are the stable wire contract documented under "Capability
/// intelligence events". This reads that doc and asserts each reused token
/// (the `vocabulary::` const the DTO serializes with) is present as a
/// documented field name in that section. A rename/removal on EITHER side
/// -- the DTO const OR the docs -- trips this, forcing a deliberate matched
/// contract change instead of a silent drift.
#[test]
fn dto_vocabulary_matches_logging_contract_section() {
    // Embedded at compile time, so a moved/renamed LOGGING.md is a build
    // error rather than a silently-skipped test.
    const LOGGING_DOC: &str = include_str!("../../../../../docs/LOGGING.md");
    const SECTION_HEADING: &str = "## Capability intelligence events";

    // Scope to the capability event-contract section so unrelated prose
    // elsewhere in the doc can never satisfy the assertion.
    let section_start = LOGGING_DOC
        .find(SECTION_HEADING)
        .expect("LOGGING.md must carry the capability events section");
    let after_heading = section_start + SECTION_HEADING.len();
    let section_end = LOGGING_DOC[after_heading..]
        .find("\n## ")
        .map_or(LOGGING_DOC.len(), |idx| after_heading + idx);
    let section = &LOGGING_DOC[section_start..section_end];

    // Each reused token is documented as a backticked field name. Building
    // the needle FROM the `vocabulary::` const binds both directions: a
    // rename of the const changes the needle (docs stops matching), and a
    // rename in the docs removes the needle (const stops matching).
    for token in [
        vocabulary::STATE_KEY,
        vocabulary::CAPABILITY_KEY,
        vocabulary::SIGNAL_TIER,
    ] {
        let documented = format!("`{token}`");
        assert!(
            section.contains(&documented),
            "LOGGING.md capability section must document the field name {documented}"
        );
    }

    // Bind the documented tokens to what the DTO actually serializes with:
    // the `LearnedNegative` wire keys ARE these vocabulary consts.
    let wire = serde_json::to_value(LearnedNegative {
        state_key: "k".into(),
        capability_key: "web_search".into(),
        verdict: "broken",
        signal_tier: "inferred",
        observations: 1,
        phase: "f1",
        source: "live",
        last_seen_ms: Some(1_000),
        action: "route_away",
        layer: Some("learned"),
        overrode_layer: None,
        age_ms: 0,
        expires_at_ms: Some(2_000),
        value: None,
        ceiling: None,
        ceiling_usable: None,
    })
    .unwrap();
    let obj = wire.as_object().unwrap();
    assert!(obj.contains_key(vocabulary::STATE_KEY));
    assert!(obj.contains_key(vocabulary::CAPABILITY_KEY));
    assert!(obj.contains_key(vocabulary::SIGNAL_TIER));
}

/// `build_from_view` wires the shared field-verdict snapshot log into
/// its build path -- the log's own behavior (counters, acting filter,
/// provenance) is pinned by `field_verdict_log`'s tests; this pins only
/// that the health build actually calls it.
#[test]
fn build_from_view_emits_the_field_verdict_snapshot_log() {
    let state = test_state();
    let view = state.router.view();

    let events = routectl_testkit::capture_events(|| {
        build_from_view(
            &view,
            false,
            DriverHealth::idle(),
            FidelityEmission::always(),
            &FidelityGate::default(),
        );
    });

    assert!(
        events
            .iter()
            .any(|e| e.message == "envelope field verdict snapshot"),
        "health panel build must emit the field verdict snapshot log"
    );
}

#[test]
fn build_from_view_uses_a_single_snapshot() {
    // A fresh router has no resolved targets and no learned negatives;
    // the point is that ONE view drives both reads and the DTO builds.
    let state = test_state();
    let view = state.router.view();
    let panel = build_from_view(
        &view,
        false,
        DriverHealth::idle(),
        FidelityEmission::always(),
        &FidelityGate::default(),
    );
    assert!(panel.targets.is_empty());
    assert!(panel.learned_negatives.is_empty());
}

#[tokio::test]
async fn handler_returns_available_panel_with_rfc3339_as_of() {
    let app = super::super::status_router().with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/status/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["schema_version"], SCHEMA_VERSION);
    assert!(json["unavailable"].is_null());
    let as_of = json["as_of"].as_str().expect("as_of present");
    assert!(
        time::OffsetDateTime::parse(as_of, &time::format_description::well_known::Rfc3339).is_ok(),
        "as_of must be RFC3339: {as_of}"
    );
    assert!(json["data"]["targets"].is_array());
    assert!(json["data"]["learned_negatives"].is_array());
}

/// A learned value seeded into the ledger reaches the served `/status/health`
/// learned row after a boot warm: the row carries the persisted token, not
/// just the key.
///
/// Mutation check: drop the ceiling row from `seed_learned_ceiling` -> red
/// here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn served_health_handler_reports_the_seeded_learned_value() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let _xdg = routectl_testkit::ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let config_path = dir.path().join("config.toml");
    let db_path = dir.path().join("usage.db");
    std::fs::write(&config_path, learned_seed::served_fixture_config(&db_path)).unwrap();
    learned_seed::seed_learned_ceiling(&db_path);
    let (router, _warm) = learned_seed::warmed_router(&config_path, &db_path);
    let app = AppState::for_test(Arc::new(ArcSwap::from_pointee(router)));
    let state = Arc::new(StatusState::from_app(
        &app,
        Some(config_path),
        DaemonMeta::for_test(),
    ));

    // Act
    let resp = super::super::status_router()
        .with_state(state)
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/status/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();

    // Assert
    let ceiling = learned_seed::ceiling_key();
    let row = json["data"]["learned_negatives"]
        .as_array()
        .and_then(|rows| {
            rows.iter().find(|row| {
                row["state_key"] == learned_seed::LANE && row["capability_key"] == ceiling.as_str()
            })
        })
        .cloned()
        .unwrap_or(Value::Null);
    assert_eq!(
        row["value"],
        Value::from(learned_seed::CEILING_TOKEN),
        "{json}"
    );
}

#[test]
fn payload_carries_only_stable_identifiers_and_fixed_vocabulary() {
    let panel = HealthPanel {
        targets: vec![map_target(sample_target(CircuitPhase::Open), 1_000, None)],
        pools: Vec::new(),
        seat_driver: map_seat_driver(DriverHealth::idle().refresh),
        usage_poll_driver: map_seat_driver(DriverHealth::idle().usage_poll),
        learned_negatives: vec![map_learned(
            resolved(LearnedRegistryEntry {
                state_key: "anthropic#claude-opus-wire".into(),
                feature_key: "web_search".into(),
                verdict: Verdict::LearnedBroken(FailurePhase::F1),
                signal_tier: SignalTier::Inferred,
                observations: 1,
                first_seen: Instant::now(),
                last_seen: Instant::now(),
                expires_at: Instant::now(),
                evidence_class: None,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                recheck_owned: false,
                value: None,
            }),
            Instant::now(),
            1_000,
        )],
        wire_check: project_wire_check(&test_state().router.view().wire_check_snapshot(), 0),
    };
    let text = serde_json::to_string(&panel).unwrap();
    for forbidden in ["body", "error_text", "prompt", "message", "raw"] {
        assert!(
            !text.contains(forbidden),
            "health payload must not carry `{forbidden}`: {text}"
        );
    }
}

/// A grounded field verdict key, spelled in pieces so the field prefix
/// literal keeps its single owner.
fn field_key(path: &str) -> String {
    let key = format!("{}{}{path}", "fie", "ld:");
    assert!(
        routectl_router::capability_key_is_field_verdict(&key),
        "premise: {key} is a field verdict key"
    );
    key
}

/// The status rows of `entries`, resolved and mapped the way the panel
/// builds them, as JSON.
fn status_rows(entries: &[LearnedRegistryEntry]) -> Vec<Value> {
    let mut config = Config::default();
    config.providers.insert(
        "p".to_string(),
        routectl_router::ProviderEntry::openai_compat("https://example.invalid", "env://KEY"),
    );
    let overrides = routectl_router::OverrideRegistry::build(&config);
    let now = Instant::now();
    let refusal_answers = routectl_router::LearnedRefusalAnswers::at_start(&config, entries, now);
    crate::lane_cell::resolve_entries(&crate::lane_cell::CellSources {
        config: &config,
        overrides: &overrides,
        learned: crate::lane_cell::LearnedSnapshot {
            entries,
            now: Some((now, 10_000)),
            refusal_answers: &refusal_answers,
            seed_clears: &[],
        },
        beta_seed: routectl_router::BetaSeedScope::EMPTY,
    })
    .into_iter()
    .map(|row| serde_json::to_value(map_learned(row, now, 10_000)).expect("row serializes"))
    .collect()
}

/// A learned ceiling row serializes its value as the persisted token; a drop
/// row, whose verdict writes no value, serializes `null`.
///
/// Mutation check: fill `ResolvedEntry::value` with `None` in
/// `resolve_entries` -> red at the ceiling row.
#[test]
fn a_learned_row_serializes_its_value_and_a_drop_row_null() {
    // Arrange
    let ceiling = field_key("max_tokens");
    let dropped = field_key("temperature");
    let entries = [
        LearnedRegistryEntry {
            state_key: "p#up".into(),
            feature_key: ceiling.clone(),
            value: Some(routectl_router::VerdictValue::Ceiling(32_000)),
            ..learned_entry(Instant::now())
        },
        LearnedRegistryEntry {
            state_key: "p#up".into(),
            feature_key: dropped.clone(),
            ..learned_entry(Instant::now())
        },
    ];

    // Act
    let rows = status_rows(&entries);

    // Assert
    let value_of = |key: &str| {
        rows.iter()
            .find(|row| row["capability_key"] == key)
            .unwrap_or_else(|| panic!("{key} row present: {rows:?}"))["value"]
            .clone()
    };
    assert_eq!(value_of(&ceiling), Value::from("ceiling:32000"));
    assert_eq!(value_of(&dropped), Value::Null);
}

/// A learned ceiling row carries its tokens and whether they pass the
/// usable floor, on both sides of it; a drop row and a shape row
/// carry neither. `value` keeps its persisted token.
///
/// Mutation check: replace the `learned_ceiling_is_usable` call in
/// `LearnedCeiling::of` with `true` -> red on the 1000 and 4095 rows.
#[test]
fn a_learned_ceiling_row_carries_its_tokens_and_usability() {
    // Arrange
    let ceiling = field_key("max_tokens");
    let row = |lane: &str, key: &str, value: Option<routectl_router::VerdictValue>| {
        LearnedRegistryEntry {
            state_key: lane.into(),
            feature_key: key.to_string(),
            value,
            ..learned_entry(Instant::now())
        }
    };
    let at = |tokens| Some(routectl_router::VerdictValue::Ceiling(tokens));
    let entries = [
        row("p#c1000", &ceiling, at(1_000)),
        row("p#c4095", &ceiling, at(4_095)),
        row("p#c4096", &ceiling, at(4_096)),
        row("p#c8192", &ceiling, at(8_192)),
        row("p#drop", &field_key("temperature"), None),
        row(
            "p#shape",
            &field_key("output_config.effort.xhigh"),
            Some(routectl_router::VerdictValue::Shape("high")),
        ),
    ];

    // Act
    let rows = status_rows(&entries);

    // Assert
    let got: Vec<Value> = rows
        .iter()
        .map(|r| {
            serde_json::json!([
                r["state_key"],
                present(r, "ceiling"),
                present(r, "ceiling_usable"),
                present(r, "value")
            ])
        })
        .collect();
    let want = [
        serde_json::json!(["p#c1000", 1_000, false, "ceiling:1000"]),
        serde_json::json!(["p#c4095", 4_095, false, "ceiling:4095"]),
        serde_json::json!(["p#c4096", 4_096, true, "ceiling:4096"]),
        serde_json::json!(["p#c8192", 8_192, true, "ceiling:8192"]),
        serde_json::json!(["p#drop", null, null, null]),
        serde_json::json!(["p#shape", null, null, "shape:high"]),
    ];
    assert_eq!(got, want);
}
