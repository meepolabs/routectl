//! The `cache` section: lanes whose caller cache markers drew no cache
//! activity over the cache-ignore window, read from the usage ledger.
//!
//! Report only. A lane reading `ignoring` is a Warn, never a Fail, so the
//! section never moves the exit code. The wording stays "markers sent, no cache
//! activity": the ledger cannot tell an upstream that dropped the markers from
//! a marker lost before the wire.

use std::path::Path;
use std::time::Duration;

use routectl_router::{CacheMarkersPanel, Config, Finding, Status};

use crate::cache_ignore::{
    CACHE_IGNORE_WINDOW, CacheIgnoreLaneReport, CacheIgnoreReport, CacheIgnoreStatus, LaneVerdict,
    NotEvaluatedProvider, NotEvaluatedReason, read_cache_ignore_report,
};
use crate::commands::seat_report::safe;

use super::DoctorContext;
use super::served::GatherSources;

const SECTION: &str = "cache";

/// The budget of each ledger read in the CLI `routectl doctor` (the
/// cache-ignore report and the would-trim panel): a one-shot diagnostic the
/// operator waits on, so it may take longer than a dashboard poll.
pub(super) const DISK_CACHE_READ_BUDGET: Duration = Duration::from_secs(2);

/// The budget of each ledger read in the served `/status/doctor` panel. The
/// panel runs [`SERVED_LEDGER_READS`] of them in sequence, the cache-ignore
/// report and the whole-ledger would-trim panel, each bounding its own open
/// and query. Together they draw on the `/status` aggregate's
/// `AGGREGATE_RESERVE_MS` (1000 ms, see `server::status_gate`), which the
/// health and config panels and the response write also need, so the two
/// take at most half of it. The bench
/// `query::cache_ignore::tests::a_million_row_ledger_answers_inside_the_served_budget`
/// in routectl-usage times the cache-ignore query alone (1M rows, 60k in the
/// window, warm OS cache) against this number.
pub(super) const SERVED_CACHE_READ_BUDGET: Duration = Duration::from_millis(250);

/// The budgeted ledger reads one served doctor gather runs.
const SERVED_LEDGER_READS: u128 = 2;

const _: () = assert!(
    SERVED_CACHE_READ_BUDGET.as_millis() * SERVED_LEDGER_READS * 2
        <= crate::server::status_gate::AGGREGATE_RESERVE_MS as u128
);

/// The per-read ledger budget for a gather from `sources`.
pub(super) fn read_budget(sources: &GatherSources) -> Duration {
    match sources {
        GatherSources::Disk => DISK_CACHE_READ_BUDGET,
        GatherSources::Served(inputs) => inputs.cache_read_budget(),
    }
}

/// The cache-ignore report over the window ending at `now_ms`, read from the
/// ledger at `db_path` on a connection of its own with `budget` bounding the
/// open and the query.
pub(super) fn gather_cache_ignore(
    db_path: &Path,
    config: &Config,
    budget: Duration,
    now_ms: i64,
) -> CacheIgnoreReport {
    read_cache_ignore_report(db_path, config, now_ms, budget)
}

/// One Warn per `ignoring` lane, one Pass summary when the ledger answered,
/// one Pass `unavailable: <class>` when it did not, and one Pass per
/// not-evaluated reason naming the providers it applies to, when any exist.
pub(super) fn section_cache(ctx: &DoctorContext) -> Vec<Finding> {
    let report = &ctx.cache_ignore;
    let mut findings: Vec<Finding> = report
        .lanes
        .iter()
        .filter(|lane| lane.verdict == LaneVerdict::Ignoring)
        .map(ignoring_lane_finding)
        .collect();
    findings.push(status_finding(report));
    findings.extend(not_evaluated_findings(&report.not_evaluated));
    findings
}

const fn window_hours() -> u64 {
    CACHE_IGNORE_WINDOW.as_secs() / 3600
}

fn lane_name(lane: &CacheIgnoreLaneReport) -> String {
    let ids = lane.identifiers();
    let seat = ids.seat.map_or_else(String::new, |seat| format!("#{seat}"));
    let model = ids.model.unwrap_or_else(|| "-".to_string());
    format!("lane {}{seat} {model}", ids.provider)
}

/// `n` followed by `noun`, with an `s` unless `n` is one.
fn counted(n: impl Into<i64>, noun: &str) -> String {
    let n = n.into();
    let plural = if n == 1 { "" } else { "s" };
    format!("{n} {noun}{plural}")
}

fn ignoring_lane_finding(lane: &CacheIgnoreLaneReport) -> Finding {
    Finding {
        section: SECTION,
        name: lane_name(lane),
        status: Status::Warn,
        detail: format!(
            "markers sent, no cache activity: {} in {} over the last {} h \
             carried the caller's cache markers and read and wrote no cache (kind {})",
            counted(lane.evidence_turns, "turn"),
            counted(lane.sessions, "session"),
            window_hours(),
            safe(&lane.provider_kind),
        ),
        remediation: Some(format!(
            "check that the upstream behind provider `{}` caches prompts and that the caller's \
             markers reach it; if it reports no cache usage, stop evaluating it by setting both \
             keys, {}, keeping supports_top_level_cache_control at its current value; routing \
             is unchanged",
            lane.identifiers().provider,
            capability_setting(lane.supports_top_level_cache_control, false),
        )),
    }
}

/// The `cache_capability` table that sets `cache_hit_observable` and keeps
/// `supports_top_level_cache_control` at the provider's current value: the
/// table needs both keys, and a guessed one changes auto-emit.
fn capability_setting(
    supports_top_level_cache_control: bool,
    cache_hit_observable: bool,
) -> String {
    format!(
        "`cache_capability = {{ supports_top_level_cache_control = \
         {supports_top_level_cache_control}, cache_hit_observable = {cache_hit_observable} }}`"
    )
}

fn status_finding(report: &CacheIgnoreReport) -> Finding {
    let detail = match report.status {
        CacheIgnoreStatus::Unavailable(class) => format!("unavailable: {class}"),
        CacheIgnoreStatus::Evaluated => evaluated_detail(&CacheMarkerCounts::fold(report)),
    };
    Finding {
        section: SECTION,
        name: "cache markers".to_string(),
        status: Status::Pass,
        detail,
        remediation: None,
    }
}

/// The `cache markers` counts as a report panel: `Evaluated` from the same
/// fold the Pass sentence reads, `Unavailable` with the ledger's class.
pub(super) fn cache_markers_panel(report: &CacheIgnoreReport) -> CacheMarkersPanel {
    match report.status {
        CacheIgnoreStatus::Unavailable(code) => CacheMarkersPanel::Unavailable { code },
        CacheIgnoreStatus::Evaluated => {
            let counts = CacheMarkerCounts::fold(report);
            CacheMarkersPanel::Evaluated {
                window_hours: window_hours(),
                lanes_evaluated: counts.lanes,
                ignoring: counts.ignoring,
                clear: counts.clear,
                insufficient: counts.insufficient,
                truncated: counts.truncated,
            }
        }
    }
}

/// The lane tally behind both the `cache markers` sentence and its panel.
struct CacheMarkerCounts {
    lanes: i64,
    ignoring: i64,
    clear: i64,
    insufficient: i64,
    truncated: bool,
}

impl CacheMarkerCounts {
    fn fold(report: &CacheIgnoreReport) -> Self {
        let count = |verdict: LaneVerdict| {
            let n = report.lanes.iter().filter(|l| l.verdict == verdict).count();
            i64::try_from(n).unwrap_or(i64::MAX)
        };
        Self {
            lanes: i64::try_from(report.lanes.len()).unwrap_or(i64::MAX),
            ignoring: count(LaneVerdict::Ignoring),
            clear: count(LaneVerdict::Clear),
            insufficient: count(LaneVerdict::Insufficient),
            truncated: report.truncated,
        }
    }
}

fn evaluated_detail(counts: &CacheMarkerCounts) -> String {
    let truncated = if counts.truncated {
        "; more lanes than listed, the rest not evaluated"
    } else {
        ""
    };
    format!(
        "{} evaluated over the last {} h: {} with markers sent and no cache activity, {} with \
         cache activity, {} with too few turns to judge{truncated}",
        counted(counts.lanes, "lane"),
        window_hours(),
        counts.ignoring,
        counts.clear,
        counts.insufficient,
    )
}

/// One Pass per reason any configured provider is not evaluated, naming
/// those providers.
fn not_evaluated_findings(providers: &[NotEvaluatedProvider]) -> Vec<Finding> {
    NotEvaluatedReason::ALL
        .into_iter()
        .filter_map(|reason| {
            let listed: Vec<&NotEvaluatedProvider> =
                providers.iter().filter(|p| p.reason == reason).collect();
            (!listed.is_empty()).then(|| not_evaluated_finding(reason, &listed))
        })
        .collect()
}

fn not_evaluated_finding(
    reason: NotEvaluatedReason,
    providers: &[&NotEvaluatedProvider],
) -> Finding {
    let (name, remediation) = match reason {
        NotEvaluatedReason::HitsNotObservable => (
            "unobservable providers",
            Some(observable_remediation(providers)),
        ),
        NotEvaluatedReason::ConverseShape => ("converse providers", None),
    };
    let names: Vec<String> = providers.iter().map(|p| safe(&p.provider)).collect();
    Finding {
        section: SECTION,
        name: name.to_string(),
        status: Status::Pass,
        detail: format!("not evaluated ({}): {}", reason.as_str(), names.join(" ")),
        remediation,
    }
}

/// Per provider, the `cache_capability` that makes its cache hits
/// observable while keeping its current top-level cache-control support.
fn observable_remediation(providers: &[&NotEvaluatedProvider]) -> String {
    let settings: Vec<String> = providers
        .iter()
        .map(|p| {
            format!(
                "`{}`: {}",
                safe(&p.provider),
                capability_setting(p.supports_top_level_cache_control, true)
            )
        })
        .collect();
    format!(
        "on a provider whose upstream reports cache usage, set both keys, keeping \
         supports_top_level_cache_control at its current value: {}",
        settings.join("; ")
    )
}

/// A cache-ignore report over `ignoring`, `clear` and `insufficient` lanes
/// of one provider, for tests that need the section's real `cache markers`
/// output without a ledger.
#[cfg(test)]
pub fn sample_report(
    ignoring: usize,
    clear: usize,
    insufficient: usize,
    truncated: bool,
) -> CacheIgnoreReport {
    use crate::cache_ignore::CacheIgnoreWindow;
    let lane = |i: usize, verdict: LaneVerdict| CacheIgnoreLaneReport {
        provider: "direct".to_string(),
        seat: None,
        model: Some(format!("model-{i}")),
        provider_kind: "anthropic-api".to_string(),
        verdict,
        evidence_turns: 4,
        active_turns: i64::from(verdict == LaneVerdict::Clear),
        sessions: 1,
        supports_top_level_cache_control: true,
    };
    let verdicts = std::iter::repeat_n(LaneVerdict::Ignoring, ignoring)
        .chain(std::iter::repeat_n(LaneVerdict::Clear, clear))
        .chain(std::iter::repeat_n(LaneVerdict::Insufficient, insufficient));
    CacheIgnoreReport {
        window: CacheIgnoreWindow::ending_at(0),
        status: CacheIgnoreStatus::Evaluated,
        lanes: verdicts.enumerate().map(|(i, v)| lane(i, v)).collect(),
        evaluated: vec!["direct".to_string()],
        not_evaluated: Vec::new(),
        truncated,
    }
}

/// The section's `cache markers` Pass and panel for `report`.
#[cfg(test)]
pub fn markers_finding_and_panel(report: &CacheIgnoreReport) -> (Finding, CacheMarkersPanel) {
    (status_finding(report), cache_markers_panel(report))
}

#[cfg(test)]
#[path = "cache_section_tests.rs"]
mod tests;
