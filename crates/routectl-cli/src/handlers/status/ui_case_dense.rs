//! The dense review case: the five-seat pool beside a passthrough-style
//! twin of its upstream, the models of nine more entries priced from
//! a table of its own, a lane whose responses changed in transit on a dozen
//! paths, learned capabilities in every verdict and evidence grade, a whole offline doctor
//! report and a day of mixed traffic. Everything the shared case code does
//! not already build is built here, through the same panel builders.

use std::time::{Duration, Instant};

use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier, Verdict};
use routectl_core::failure_class::LastOutcome;
use routectl_core::wire_check::WirePath;
use routectl_router::prices::{PriceTable, parse_and_validate};
use routectl_router::router::RouteTargetStatus;
use routectl_router::runtime_state::{CircuitPhase, ProviderGateStatus};
use routectl_router::wire_check_state::{CheckOutcome, WireCheckState, WireTransitSnapshot};
use routectl_router::{Config, DoctorReport, Finding, LearnedRegistryEntry, StateKey};

use super::super::Panel;
use super::super::doctor::DoctorPanel;
use super::super::models::ModelsPanel;
use super::super::models::fixture::{ModelsState, learned_entry, models_panel_over};
use super::super::query::fixture::{LedgerRow, RowCredential};
use super::super::router_view::AccountCredential;
use super::{CaseState, UPSTREAM, closed, target};
use crate::commands::doctor::fixture::{OfflineInputs, offline_report};
use routectl_auth::LocalProbe;

const MIN_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MIN_MS;

/// The entry that relays the client's own credential to the pool's
/// upstream, and the model on it.
pub(super) const RELAY_ENTRY: &str = "relay";
const RELAY_MODEL: &str = "sonnet-relay";

/// The seat lane whose responses changed in transit.
pub(super) const TRANSIT_LANE: &str = "seat-1#claude-sonnet-4-5";

/// The entry whose secret reference does not resolve.
const UNRESOLVED_ENTRY: &str = "moonshot";

/// The managed secret file no entry references.
const ORPHAN_SECRET: &str = "old-relay-key";

/// One `[providers]` entry beside the pool: its name, its block, its ledger
/// kind, and its models as `(nickname, upstream)`.
struct Entry {
    name: &'static str,
    block: &'static str,
    kind: &'static str,
    models: &'static [(&'static str, &'static str)],
}

const ENTRIES: [Entry; 9] = [
    Entry {
        name: RELAY_ENTRY,
        block: "format = \"anthropic-messages\"\nbase_url = \"https://api.anthropic.com\"\n\
                credential = \"forwarded\"\nauth = \"bearer\"\n",
        kind: "anthropic-api",
        models: &[(RELAY_MODEL, UPSTREAM)],
    },
    Entry {
        name: "anthropic",
        block: "format = \"anthropic-messages\"\nbase_url = \"https://api.anthropic.com\"\n\
                credential = \"env://CASE_ANTHROPIC_KEY\"\nauth = \"x-api-key\"\n",
        kind: "anthropic-api",
        models: &[
            ("haiku", "claude-haiku-4-5"),
            ("haiku-5", "claude-haiku-5-5"),
            ("opus", "claude-opus-4-5"),
            ("opus-4-7", "claude-opus-4-7"),
            ("opus-max", "claude-opus-5-5"),
            ("sonnet-4-6", "claude-sonnet-4-6"),
            ("sonnet-5", "claude-sonnet-5"),
            ("fable", "claude-fable-5"),
        ],
    },
    Entry {
        name: "openai",
        block: "format = \"openai-responses\"\nbase_url = \"https://api.openai.com/v1\"\n\
                credential = \"env://CASE_OPENAI_KEY\"\nauth = \"bearer\"\n",
        kind: "openai-responses",
        models: &[
            ("gpt-5", "gpt-5"),
            ("gpt-5-mini", "gpt-5-mini"),
            ("gpt-5-nano", "gpt-5-nano"),
            ("gpt-5.4", "gpt-5.4"),
            ("gpt-5.5", "gpt-5.5"),
            ("gpt-4.1", "gpt-4.1"),
        ],
    },
    Entry {
        name: "deepseek",
        block: "format = \"openai-chat\"\nbase_url = \"https://api.deepseek.com\"\n\
                credential = \"env://CASE_DEEPSEEK_KEY\"\nauth = \"bearer\"\n",
        kind: "openai-compat",
        models: &[
            ("deepseek-flash", "deepseek-v4-flash"),
            ("deepseek-pro", "deepseek-v4-pro"),
        ],
    },
    Entry {
        name: "zai",
        block: "format = \"openai-chat\"\nbase_url = \"https://api.z.ai/api/paas/v4\"\n\
                credential = \"env://CASE_ZAI_KEY\"\nauth = \"bearer\"\n",
        kind: "openai-compat",
        models: &[
            ("glm-5", "glm-5"),
            ("glm-5.1", "glm-5.1"),
            ("glm-5.3", "glm-5.3"),
            ("glm-flash", "glm-4.7-flash"),
        ],
    },
    Entry {
        name: UNRESOLVED_ENTRY,
        block: "format = \"openai-chat\"\nbase_url = \"https://api.moonshot.ai/v1\"\n\
                credential = \"env://CASE_MOONSHOT_KEY\"\nauth = \"bearer\"\n",
        kind: "openai-compat",
        models: &[
            ("kimi-k3", "kimi-k3"),
            ("kimi-k3.1", "kimi-k3.1-pro"),
            ("kimi-k2.6", "kimi-k2.6"),
        ],
    },
    Entry {
        name: "bed-claude",
        block: "format = \"bedrock-invoke\"\ncloud = { name = \"aws\", region = \"us-east-1\" }\n\
                credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n",
        kind: "bedrock",
        models: &[
            ("bed-sonnet", "anthropic.claude-sonnet-4-5-20250929-v1:0"),
            ("bed-haiku", "anthropic.claude-haiku-4-5-20251001-v1:0"),
        ],
    },
    Entry {
        name: "bed-nova",
        block: "format = \"bedrock-converse\"\ncloud = { name = \"aws\", region = \"us-east-1\" }\n\
                credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n",
        kind: "bedrock",
        models: &[("nova", "amazon.nova-pro-v1:0")],
    },
    Entry {
        name: "local",
        block: "format = \"openai-chat\"\nbase_url = \"http://127.0.0.1:11434/v1\"\n\
                credential = \"env://CASE_LOCAL_KEY\"\nauth = \"bearer\"\n",
        kind: "openai-compat",
        models: &[
            ("local-llama", "llama-3.3-70b"),
            ("local-qwen", "qwen3-32b"),
        ],
    },
];

/// The entries, models and settings the dense case adds to the pool's
/// config: `glm-5` priced in its own block, `kimi-k2.6` with a zero output
/// limit the validator refuses, `opus-max` with its own first-content
/// timeout, and two seats that may not send a capability.
pub(super) fn config_text() -> String {
    let mut text = String::new();
    for entry in &ENTRIES {
        text.push_str(&format!("[providers.{}]\n{}", entry.name, entry.block));
        for (nickname, upstream) in entry.models {
            text.push_str(&format!(
                "[models.\"{nickname}\"]\nprovider = \"{}\"\nupstream = \"{upstream}\"\n",
                entry.name
            ));
            text.push_str(match *nickname {
                "glm-5" => "pricing = { input_per_mtok = 0.9, output_per_mtok = 3.2 }\n",
                "kimi-k2.6" => "max_output_tokens = 0\n",
                "opus-max" => "stream_first_byte_timeout_ms = 300000\n",
                _ => "",
            });
        }
    }
    text.push_str(
        "[capability.overrides.\"seat-1\"]\nunsupported = [\"forced_tool_choice\"]\n\
         [capability.overrides.\"seat-2\"]\nunsupported = [\"computer_use\", \"forced_tool_choice\"]\n",
    );
    text
}

/// One table provider: its id, its host, the entries whose upstreams it
/// lists, and its input and output rate.
type TableProvider = (
    &'static str,
    Option<&'static str>,
    &'static [&'static str],
    f64,
    f64,
);

/// The dense case's price table. The `local` entry is in none of its
/// providers, so its models stay unpriced.
const TABLE_PROVIDERS: [TableProvider; 6] = [
    ("anthropic", None, &[RELAY_ENTRY, "anthropic"], 3.0, 15.0),
    ("openai", None, &["openai"], 1.25, 10.0),
    (
        "deepseek",
        Some("https://api.deepseek.com"),
        &["deepseek"],
        0.28,
        0.42,
    ),
    (
        "zai",
        Some("https://api.z.ai/api/paas/v4"),
        &["zai"],
        0.6,
        2.2,
    ),
    (
        "moonshotai",
        Some("https://api.moonshot.ai/v1"),
        &[UNRESOLVED_ENTRY],
        0.6,
        2.5,
    ),
    (
        "amazon-bedrock",
        None,
        &["bed-claude", "bed-nova"],
        3.0,
        15.0,
    ),
];

/// [`TABLE_PROVIDERS`] as the bytes of a `prices.json`, cache reads at a
/// tenth of the input rate and 5-minute writes at five quarters of it.
pub(super) fn prices_json() -> Vec<u8> {
    let providers: Vec<serde_json::Value> = TABLE_PROVIDERS
        .iter()
        .map(|&(id, api_host, entries, input, output)| {
            let models: Vec<serde_json::Value> = ENTRIES
                .iter()
                .filter(|entry| entries.contains(&entry.name))
                .flat_map(|entry| entry.models)
                .map(|&(_, upstream)| {
                    serde_json::json!({
                        "id": upstream,
                        "input": input,
                        "output": output,
                        "cache_read": input / 10.0,
                        "cache_write_5m": input * 1.25,
                    })
                })
                .collect();
            let mut provider = serde_json::json!({"id": id, "models": models});
            if let Some(host) = api_host {
                provider["api_host"] = host.into();
            }
            provider
        })
        .collect();
    let table = serde_json::json!({
        "schema_version": 1,
        "generated_at": "2026-11-05",
        "providers": providers,
    });
    table.to_string().into_bytes()
}

pub(super) fn price_table() -> PriceTable {
    parse_and_validate(&prices_json()).expect("a valid price table")
}

/// How long ago the relay's breaker first opened.
const RELAY_OPEN_MIN: u64 = 4;

/// Every model beside the pool as a target, each entry's credential usable:
/// the relay's breaker open after a server error with its window lapsed, so
/// the next request is its retry; every other target closed, those carrying
/// traffic having settled an ok request. The relay forwards the client's
/// credential, so it names no account.
pub(super) fn add_targets(state: &mut CaseState) {
    for entry in &ENTRIES {
        let account = format!("#{}", entry.name);
        for &(nickname, upstream) in entry.models {
            let served = SERVED_MODELS.iter().any(|m| m.0 == nickname);
            let gate = if entry.name == RELAY_ENTRY {
                retrying(RELAY_OPEN_MIN)
            } else {
                closed(served)
            };
            state.targets.push(RouteTargetStatus {
                upstream: upstream.to_string(),
                learned_lane: StateKey::parse(&format!("{}#{upstream}", entry.name)),
                account: (entry.name != RELAY_ENTRY).then(|| account.clone()),
                ..target(nickname, entry.name, None, &account, gate)
            });
        }
        if entry.name != RELAY_ENTRY {
            state
                .credentials
                .insert(account, AccountCredential::usable());
        }
    }
}

fn retrying(minutes: u64) -> ProviderGateStatus {
    ProviderGateStatus {
        circuit: CircuitPhase::HalfOpenReady,
        circuit_open_elapsed: Some(Duration::from_mins(minutes)),
        first_opened_elapsed: Some(Duration::from_mins(minutes)),
        last_outcome: Some(LastOutcome::Http5xx),
        last_outcome_elapsed: Some(Duration::from_mins(minutes)),
        ..closed(true)
    }
}

/// Learned capabilities on three seats in every verdict and every grade of
/// evidence, each on a well-known key: works and an explicit refusal on each
/// seat, a different mix per seat; on the third seat also an unconfirmed
/// suspicion, a corroborated advisory one and a probe-confirmed refusal; and
/// on the second a suspicion under the operator's own override. The rest are
/// never seen.
pub(super) fn learned(now: Instant) -> Vec<LearnedRegistryEntry> {
    let works = Verdict::VerifiedWorking;
    let refused = Verdict::LearnedBroken(FailurePhase::F1);
    let mut entries: Vec<LearnedRegistryEntry> = [
        ("seat-1", "web_search", works),
        ("seat-1", "thinking", works),
        ("seat-1", "prompt_caching", works),
        ("seat-1", "computer_use", refused),
        ("seat-2", "web_search", refused),
        ("seat-2", "structured_output", works),
        ("seat-2", "thinking", works),
        ("seat-3", "prompt_caching", works),
        ("seat-3", "reasoning_replay", refused),
    ]
    .into_iter()
    .map(|(entry, key, verdict)| seat_entry(entry, key, verdict, now))
    .collect();
    entries.extend([
        suspicion("seat-3", "web_search", now),
        LearnedRegistryEntry {
            phase: FailurePhase::F3,
            ..seat_entry(
                "seat-3",
                "thinking",
                Verdict::LearnedBroken(FailurePhase::F3),
                now,
            )
        },
        LearnedRegistryEntry {
            source: EvidenceSource::Probe,
            ..seat_entry("seat-3", "structured_output", refused, now)
        },
        suspicion("seat-2", "computer_use", now),
    ]);
    entries
}

fn seat_entry(entry: &str, key: &str, verdict: Verdict, now: Instant) -> LearnedRegistryEntry {
    learned_entry(
        &format!("{entry}#{UPSTREAM}"),
        key.to_string(),
        verdict,
        now,
    )
}

/// A negative seen once on an inferred signal: shown, waiting to be
/// corroborated.
fn suspicion(entry: &str, key: &str, now: Instant) -> LearnedRegistryEntry {
    LearnedRegistryEntry {
        signal_tier: SignalTier::Inferred,
        observations: 1,
        ..seat_entry(entry, key, Verdict::LearnedBroken(FailurePhase::F1), now)
    }
}

/// The response paths that changed on the transit lane, each with how many
/// checks it changed in: twelve paths, no two counts equal.
const CHANGED_PATHS: [(&[&str], u64); 12] = [
    (&["usage", "cache_creation_input_tokens"], 14),
    (&["usage", "server_tool_use"], 12),
    (&["content", "0", "citations"], 11),
    (&["stop_sequence"], 9),
    (&["usage", "service_tier"], 8),
    (&["content", "1", "signature"], 7),
    (&["container"], 6),
    (&["usage", "cache_creation", "ephemeral_1h_input_tokens"], 5),
    (&["context_management"], 4),
    (&["content", "0", "thinking"], 3),
    (&["usage", "inference_geo"], 2),
    (&["model"], 1),
];

fn wire_path(segments: &[&str]) -> WirePath {
    segments
        .iter()
        .fold(WirePath::root(), |path, segment| match segment.parse() {
            Ok(index) => path.index(index),
            Err(_) => path.child(segment),
        })
}

/// The wire check's tally since three hours before `now_ms`: the transit
/// lane checked 40 times, 14 of them changed, on the twelve paths; the
/// relay lane checked six times, two changed on one path.
fn transit(now_ms: i64) -> WireTransitSnapshot {
    let state = WireCheckState::default();
    let lane = StateKey::parse(TRANSIT_LANE).expect("a lane key");
    let paths: Vec<(WirePath, u64)> = CHANGED_PATHS
        .iter()
        .map(|&(segments, count)| (wire_path(segments), count))
        .collect();
    for round in 0..14 {
        let changed = paths
            .iter()
            .filter(|(_, count)| *count > round)
            .map(|(path, _)| path);
        state.record_transit(Some(&lane), CheckOutcome::Loss, changed);
    }
    for _ in 0..26 {
        state.record_transit(Some(&lane), CheckOutcome::Clean, std::iter::empty());
    }
    let relay = StateKey::parse(&format!("{RELAY_ENTRY}#{UPSTREAM}")).expect("a lane key");
    let stop = wire_path(&["stop_reason"]);
    for _ in 0..2 {
        state.record_transit(Some(&relay), CheckOutcome::Loss, std::iter::once(&stop));
    }
    for _ in 0..4 {
        state.record_transit(Some(&relay), CheckOutcome::Clean, std::iter::empty());
    }
    let mut snapshot = state.transit_snapshot();
    snapshot.started_ms =
        u64::try_from(now_ms - 3 * HOUR_MS).expect("the fixture instant is after the epoch");
    snapshot
}

/// The models panel over `state` at `now_ms`, with the learned entries and
/// the transit tally.
pub(super) fn models_panel(config: &Config, state: &CaseState, now_ms: i64) -> Panel<ModelsPanel> {
    let now = Instant::now();
    let learned = learned(now);
    models_panel_over(
        config,
        ModelsState {
            targets: state.targets.clone(),
            credentials: state.credentials.clone(),
            learned: &learned,
            transit: transit(now_ms),
        },
        now,
        now_ms,
    )
}

/// The offline doctor report over `config` at `now_ms`: the anthropic login
/// present with `seats` stored (each `(account, token usable)`) and the
/// moonshot key unresolved, beside one managed secret no entry references.
pub(super) fn doctor_report(
    config: &Config,
    raw_config: &str,
    seats: Vec<(String, bool)>,
    now_ms: i64,
) -> DoctorReport {
    let now = Instant::now();
    offline_report(OfflineInputs {
        config: config.clone(),
        raw_config: raw_config.to_string(),
        probes: vec![
            ("anthropic", LocalProbe::Present),
            ("codex", LocalProbe::Missing),
            ("xai", LocalProbe::Missing),
            ("antigravity", LocalProbe::Missing),
        ],
        seats,
        unresolved: vec![UNRESOLVED_ENTRY],
        orphan_secrets: vec![ORPHAN_SECRET.to_string()],
        learned: learned(now),
        now: (now, now_ms),
        prices: price_table(),
    })
}

/// The doctor panel for `report` beside the reachability of `state`'s
/// targets.
pub(super) fn doctor_panel(
    report: DoctorReport,
    config: &Config,
    state: &CaseState,
    as_of: String,
) -> Panel<DoctorPanel> {
    super::super::doctor::fixture::doctor_panel_of(
        report,
        config.clone(),
        state.targets.clone(),
        as_of,
    )
}

/// The report's failing findings, as the needs-attention list reads them.
pub(super) fn failing(report: &DoctorReport) -> Vec<Finding> {
    report
        .findings
        .iter()
        .filter(|f| f.status == routectl_router::Status::Fail)
        .cloned()
        .collect()
}

/// `(input, output, cache read, cache write)` tokens.
type Tokens = (i64, i64, i64, i64);

/// `(model, entry, seat)` for every model that carried traffic, with its
/// token scale: `(input, output, cache read, cache write)` for its first
/// request, each later one adding a step. The scales are chosen so each
/// token column orders the models differently.
const SERVED_MODELS: [(&str, &str, Option<&str>, Tokens); 12] = [
    (
        "sonnet",
        "seat-1",
        Some("anthropic#s1"),
        (5_200, 1_900, 48_000, 2_400),
    ),
    (
        "sonnet",
        "seat-2",
        Some("anthropic#s2"),
        (4_100, 1_100, 36_000, 900),
    ),
    (
        "sonnet",
        "seat-3",
        Some("anthropic#s3"),
        (3_000, 700, 5_500, 350),
    ),
    (
        RELAY_MODEL,
        RELAY_ENTRY,
        None,
        (2_600, 2_300, 12_000, 6_100),
    ),
    ("haiku", "anthropic", None, (6_400, 420, 900, 150)),
    ("opus", "anthropic", None, (9_800, 3_100, 4_200, 2_900)),
    (
        "opus-max",
        "anthropic",
        None,
        (21_000, 8_800, 140_000, 31_000),
    ),
    ("gpt-5", "openai", None, (1_800, 5_200, 7_400, 40)),
    ("gpt-5-mini", "openai", None, (900, 640, 2_200, 10)),
    (
        "deepseek-pro",
        "deepseek",
        None,
        (11_500, 1_450, 64_000, 700),
    ),
    ("glm-5", "zai", None, (7_300, 2_750, 3_100, 1_200)),
    ("local-llama", "local", None, (14_200, 980, 300, 70)),
];

/// Failed requests of one model: `(request number, outcome, class)`.
type Errors = &'static [(usize, &'static str, &'static str)];

/// How many requests each served model carried, the first-token and
/// latency of its first request in ms (each later one a step slower), and
/// its failed requests.
const TRAFFIC: [(usize, i64, i64, Errors); 12] = [
    (6, 820, 6_400, &[]),
    (3, 1_150, 9_800, &[]),
    (2, 2_400, 15_200, &[(1, "upstream_error", "server-error")]),
    (3, 690, 4_100, &[]),
    (6, 310, 1_900, &[]),
    (3, 1_900, 22_000, &[(2, "upstream_error", "rate-limited")]),
    (2, 4_800, 61_000, &[]),
    (5, 560, 7_700, &[]),
    (3, 240, 2_600, &[(2, "timeout", "timeout")]),
    (4, 1_350, 12_400, &[]),
    (3, 980, 8_900, &[]),
    (3, 3_300, 18_500, &[]),
];

/// Every request the case ledger holds, all inside the last four hours of
/// `now_ms`.
pub(super) fn ledger_rows(now_ms: i64) -> Vec<LedgerRow<'static>> {
    let mut rows = Vec::new();
    for (i, (&(model, entry, seat, scale), &(count, ttfb, latency, errors))) in
        SERVED_MODELS.iter().zip(TRAFFIC.iter()).enumerate()
    {
        let (upstream, kind) = upstream_and_kind(model, entry);
        let credential = match seat {
            Some(seat) => RowCredential::Login(seat),
            None if entry == RELAY_ENTRY => RowCredential::Client,
            None => RowCredential::Key,
        };
        for n in 0..count {
            let step = i64::try_from(n).expect("a small count");
            let failed = errors.iter().find(|e| e.0 == n);
            let (outcome, class) = failed.map_or(("ok", None), |e| (e.1, Some(e.2)));
            rows.push(LedgerRow {
                id: format!("dense-{i}-{n}"),
                ts_ms: now_ms - (4 * HOUR_MS)
                    + step * 37 * MIN_MS
                    + i64::try_from(i).unwrap_or(0) * MIN_MS,
                model,
                upstream,
                provider: entry,
                kind,
                credential,
                outcome,
                class,
                tokens: (
                    scale.0 + step * 137,
                    scale.1 + step * 61,
                    scale.2 + step * 1_009,
                    scale.3 + step * 53,
                ),
                latency_ms: latency + step * 450 - 600,
                ttfb_ms: ttfb + step * 90 - 120,
            });
        }
    }
    rows
}

fn upstream_and_kind(model: &str, entry: &str) -> (&'static str, &'static str) {
    if model == "sonnet" {
        return (UPSTREAM, "anthropic-api");
    }
    ENTRIES
        .iter()
        .filter(|e| e.name == entry)
        .find_map(|e| {
            e.models
                .iter()
                .find(|m| m.0 == model)
                .map(|m| (m.1, e.kind))
        })
        .expect("every served model is configured")
}
