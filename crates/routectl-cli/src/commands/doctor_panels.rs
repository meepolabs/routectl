//! Doctor structured panels: the read-only would-trim opportunity panel and
//! the capability matrix human render.
//!
//! Computes the steady-state would-trim panel from the usage DB WITHOUT
//! writing it, and renders it as a human block. The doctor command attaches
//! the computed panel to `DoctorReport.panels` and calls the render helper for
//! its human battery. Kept apart from the doctor orchestration so the
//! compute/map/render seam is unit-testable against a temp DB.

use std::time::{Duration, Instant};

use time::OffsetDateTime;

use crate::local_time::LocalZone;

use routectl_router::{
    ACTION_MIXED, ACTION_NONE, ACTION_ROUTE_AWAY, ACTION_WITHHOLD, CapabilityMatrixPanel, Config,
    EVIDENCE_ADVISORY, EVIDENCE_AUTHORITATIVE, EVIDENCE_PENDING, EVIDENCE_VERIFIED,
    MatrixAvailability, MatrixCell, MatrixNicknameAction, MatrixReplaySummary, MatrixSource,
    MatrixWarm, SOURCE_SEED, VERDICT_MIXED, WouldTrimPanel,
};
use routectl_usage::{
    DeadlineGuard, OpenError, WouldTrimSummary, open_readonly_fastfail, would_trim_summary,
};

use super::text_table::render_table;
use super::usage::{WindowFlag, human_count, window_bounds};
use crate::server::ledger_reader::open_error_class;

/// The calendar window the doctor panel summarizes. All-time gives the
/// fullest cumulative signal for a one-shot diagnostic, so a day with no
/// recorded traffic never blanks the panel.
const DEFAULT_WINDOW: WindowFlag = WindowFlag::All;

/// Compute the would-trim panel from the usage DB, read-only.
///
/// Opens the usage DB via `open_readonly_fastfail` and summarizes the
/// would-trim opportunity over the default window
/// (`window_bounds(&crate::local_time::LocalZone::utc(), DEFAULT_WINDOW, now)`). The served status doctor polls this,
/// so a locked DB sheds after the short fast-fail busy timeout rather than
/// holding the poll on the writer's lock. Returns `None` when there is no
/// panel to show -- a missing / unmigrated / non-WAL DB, a lock that outlasts
/// the busy timeout, or any other read failure -- so the panel is best-effort
/// and never fails the surrounding diagnostic. A present DB with zero candidates returns a `Some`
/// all-zero panel, which is distinct from "no data".
///
/// `budget` bounds the open and the query together: the deadline is anchored
/// before the open, and a query still running past it is interrupted and
/// reads as no panel, like any other read failure.
///
/// `now` is passed in (never read from the clock here) so the window is
/// deterministic under test.
pub(crate) fn compute_would_trim_panel(
    config: &Config,
    zone: &LocalZone,
    now: OffsetDateTime,
    budget: Duration,
) -> Option<WouldTrimPanel> {
    let deadline = Instant::now() + budget;
    let mut db = match open_readonly_fastfail(&config.usage.db_path) {
        Ok(db) => db,
        Err(OpenError::NoData { .. } | OpenError::VersionTooOld { .. }) => return None,
        Err(e) => {
            // `OpenError` Display embeds the DB PATH; this poll fires on the
            // unauthenticated status surface whose logs ship off-host, so only
            // a fixed path-free variant class is logged, never the Display.
            tracing::debug!(
                reason = open_error_class(&e),
                "would-trim panel: usage db unavailable, omitting"
            );
            return None;
        }
    };
    let bounds = window_bounds(zone, DEFAULT_WINDOW, now);
    let summary = DeadlineGuard::install(&mut db, deadline)
        .and_then(|guard| would_trim_summary(&guard, bounds.from_ms, bounds.to_ms));
    match summary {
        Ok(summary) => Some(panel_from_summary(summary)),
        Err(e) => {
            tracing::debug!(error = %e, "would-trim panel: summary query failed, omitting");
            None
        }
    }
}

/// Map the usage-crate summary onto the router-side panel, field for field.
const fn panel_from_summary(summary: WouldTrimSummary) -> WouldTrimPanel {
    WouldTrimPanel {
        candidate_requests: summary.candidate_requests,
        would_trim_tokens: summary.would_trim_tokens,
        verdict_met: summary.verdict_met,
        verdict_unmet: summary.verdict_unmet,
        verdict_cold: summary.verdict_cold,
        verdict_unpriced: summary.verdict_unpriced,
    }
}

/// Render the would-trim panel as a human block with a remediation hint. An
/// all-zero panel renders a single clean "no opportunity" line; a panel with
/// candidates mirrors the `routectl usage` would-trim block and points at
/// `prompt-size --steady-state` for a per-request inspection.
pub(crate) fn render_would_trim_panel(panel: &WouldTrimPanel) -> String {
    if panel.candidate_requests == 0 {
        return "would-trim: no would-trim opportunity recorded (advisory)\n".to_string();
    }
    format!(
        "would-trim: {} reqs with a would-cut candidate, {} tokens (advisory; not applied)\n  \
         verdict: met={} unmet={} cold={} unpriced={}\n  \
         inspect a request: routectl prompt-size --steady-state\n",
        panel.candidate_requests,
        human_count(panel.would_trim_tokens),
        panel.verdict_met,
        panel.verdict_unmet,
        panel.verdict_cold,
        panel.verdict_unpriced,
    )
}

/// Render the capability matrix panel as a human block: a state line for
/// the learned source, a source line naming its origin, the boot warm line
/// for a resident panel, the replay tally when the replay ran, then an aligned lane-by-capability grid. Each lane renders as its
/// `provider_entry#upstream` key -- the exact string `capability purge`
/// accepts -- followed by its provider kind and the nicknames that map to
/// it. Empty and Unavailable render a distinct honest state line and still
/// show any config-derived (seed / override) cells. A lane the loaded config
/// no longer maps is marked `(unrouted)`.
#[cfg(test)]
pub(crate) fn render_capability_matrix_panel(panel: &CapabilityMatrixPanel) -> String {
    render_capability_matrix_panel_for(panel, false)
}

/// [`render_capability_matrix_panel`] with learning switched off when
/// `is_learning_off`, so a learned cell's withhold reads as the seed's.
pub(crate) fn render_capability_matrix_panel_for(
    panel: &CapabilityMatrixPanel,
    is_learning_off: bool,
) -> String {
    let mut out = String::new();
    out.push_str("capability matrix: ");
    out.push_str(&matrix_state_line(&panel.availability, panel.source));
    out.push('\n');
    out.push_str(&source_line(panel.source));
    out.push('\n');
    if let Some(warm) = &panel.warm {
        out.push_str(&warm_line(warm));
        out.push('\n');
    }
    if let Some(replay) = &panel.replay {
        out.push_str(&replay_line(replay));
        out.push('\n');
    }

    if panel.lanes.is_empty() {
        out.push_str("  no capability lanes observed\n");
        return out;
    }

    let mut rows: Vec<Vec<String>> = Vec::with_capacity(panel.lanes.len() + 2);
    rows.extend(header_rows(&panel.columns));
    for lane in &panel.lanes {
        let mut row: Vec<String> = Vec::with_capacity(panel.columns.len() + 3);
        let label = routectl_core::sanitize_for_log(&lane.lane);
        row.push(if lane.routed {
            label
        } else {
            format!("{label} (unrouted)")
        });
        row.push(if lane.provider_kind.is_empty() {
            "-".to_string()
        } else {
            lane.provider_kind.to_string()
        });
        row.push(if lane.nicknames.is_empty() {
            "-".to_string()
        } else {
            routectl_core::sanitize_for_log(&lane.nicknames.join(","))
        });
        row.extend(
            lane.cells
                .iter()
                .map(|cell| cell_token_for(cell, is_learning_off)),
        );
        rows.push(row);
    }

    for line in render_table(&rows).lines() {
        out.push_str("  ");
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// The grid's two header rows: each column's plain-language name, then its
/// technical key, which is what `[capability.overrides]` takes.
fn header_rows(columns: &[String]) -> [Vec<String>; 2] {
    let lead = |names: [&str; 3]| names.map(str::to_string).to_vec();
    let mut labels = lead(["lane", "kind", "nicknames"]);
    labels.extend(
        columns
            .iter()
            .map(|key| routectl_core::sanitize_for_log(&routectl_router::capability_label(key))),
    );
    let mut keys = lead(["", "", ""]);
    keys.extend(
        columns
            .iter()
            .map(|key| routectl_core::sanitize_for_log(key)),
    );
    [labels, keys]
}

/// The learned layer's origin: the daemon's resident registry, or a ledger
/// replay run for this report.
fn source_line(source: MatrixSource) -> String {
    let label = match source {
        MatrixSource::Resident => "resident (daemon learned registry)",
        MatrixSource::LedgerReplay => "ledger_replay (read-only replay for this report)",
    };
    format!("  source: {label}")
}

/// The resident registry's boot warm: its outcome token and, when the warm
/// replay ran, its tally. Labelled "at boot" because it never describes the
/// registry's current state.
fn warm_line(warm: &MatrixWarm) -> String {
    let token = routectl_core::sanitize_for_log(&warm.outcome);
    let outcome = match &warm.class {
        Some(class) => format!("{token} ({})", routectl_core::sanitize_for_log(class)),
        None => token,
    };
    match &warm.summary {
        Some(summary) => format!("  warm at boot: {outcome}; {}", tally_text(summary)),
        None => format!("  warm at boot: {outcome}"),
    }
}

/// The replay tally line: rows read, rows replayed, and every skip reason.
fn replay_line(replay: &MatrixReplaySummary) -> String {
    format!("  replay: {}", tally_text(replay))
}

fn tally_text(replay: &MatrixReplaySummary) -> String {
    format!(
        "{} rows read, {} replayed; skipped: vocab={} owner={} revision={} lane={} unknown={} \
         namespace={}",
        replay.loaded_rows,
        replay.replayed,
        replay.skipped_vocab,
        replay.skipped_owner,
        replay.skipped_revision,
        replay.skipped_lane,
        replay.skipped_unknown,
        replay.skipped_namespace,
    )
}

/// The honest state line for the learned source, worded for its origin: a
/// ledger replay's entries were replayed for this report, a resident
/// registry's are held live. Empty and Unavailable are distinct: an empty
/// source is readable-with-no-rows, an unavailable one could not be read (its
/// class code is surfaced). A resident panel is unavailable only through its
/// boot warm, so its line says so.
fn matrix_state_line(availability: &MatrixAvailability, source: MatrixSource) -> String {
    match (availability, source) {
        (MatrixAvailability::Available, MatrixSource::LedgerReplay) => {
            "learned registry replayed; live/probe cells are current".to_string()
        }
        (MatrixAvailability::Available, MatrixSource::Resident) => {
            "learned registry resident; live/probe cells are current".to_string()
        }
        (MatrixAvailability::Empty, _) => {
            "learned registry empty (no learned rows); seed/override cells only".to_string()
        }
        (MatrixAvailability::Unavailable { code }, MatrixSource::LedgerReplay) => {
            format!("learned registry unavailable ({code}); seed/override cells only")
        }
        (MatrixAvailability::Unavailable { code }, MatrixSource::Resident) => {
            format!("learned registry unavailable ({code}) (boot warm); seed/override cells only")
        }
    }
}

/// One cell as a compact token: `word[source]`, then `->action` when the
/// cell acts on routing, then a trailing `(stale)` marker when stale, or `-`
/// for an unknown (no-signal) cell. The word is the learned evidence
/// strength for a learned cell (`suspected (1 observation)`,
/// `possibly ignored`, `refused`, `verified`), `withheld by default` for the
/// shipped seed's withhold, and the verdict token otherwise. A learned
/// suspicion never takes the action: it says ` routing unaffected`, and when
/// the seed below it still decides the cell, names the seed's own token
/// after `; ` (`suspected (1 observation)[live] routing unaffected;
/// withheld by default[seed]->withhold`). A learned output ceiling with
/// routing authority reads as the limit it names instead
/// (`limit 8,192 tokens[live]`, or `unusable limit[live]` for a value below
/// the floor). A cell whose nicknames disagree on the verdict or the action
/// renders `mixed(nickname=action,...)` instead, because no single verdict
/// describes it; each entry adds `[word]` when the verdicts differ, the word
/// chosen and noted the same way (a learned output ceiling's entry reads its
/// limit, never `refused`). A cell a resident learned entry backs then
/// ends in ` value=<token>` (`value=-` when the verdict writes none), the
/// value being lane-wide. The precise age and timestamps live on the
/// serialized DTO, not the compact human grid. This is the grid with
/// learning on; [`cell_token_for`] takes the switch.
#[cfg(test)]
pub(crate) fn cell_token(cell: &MatrixCell) -> String {
    cell_token_for(cell, false)
}

/// [`cell_token`] with learning switched off when `is_learning_off`. A
/// learned cell then holds no routing opinion, so a `withhold` on it is the
/// seed's: the learned word says ` not in use` and the seed's withhold is
/// named after `; ` (`refused[live] not in use; withheld by
/// default[seed]->withhold`).
pub(crate) fn cell_token_for(cell: &MatrixCell, is_learning_off: bool) -> String {
    let token = if is_learning_off && is_unused_learned_withhold(cell) {
        unused_learned_token(cell)
    } else {
        signal_token(cell)
    };
    if cell.first_seen_ms.is_none() {
        return token;
    }
    let value = cell
        .value
        .as_deref()
        .map_or_else(|| "-".to_string(), routectl_core::sanitize_for_log);
    format!("{token} value={value}")
}

/// [`cell_token`] without the learned value.
fn signal_token(cell: &MatrixCell) -> String {
    let verdict_mixed = cell.verdict == VERDICT_MIXED;
    if verdict_mixed || cell.action == ACTION_MIXED {
        let actions: Vec<String> = cell
            .nickname_actions
            .iter()
            .map(|n| {
                let verdict = if verdict_mixed {
                    format!("[{}]", nickname_word(n, cell))
                } else {
                    String::new()
                };
                format!(
                    "{}={}{verdict}",
                    routectl_core::sanitize_for_log(&n.nickname),
                    n.action
                )
            })
            .collect();
        return format!("{ACTION_MIXED}({})", actions.join(","));
    }
    match cell.source {
        None => "-".to_string(),
        Some(source) if cell.evidence == Some(EVIDENCE_AUTHORITATIVE) => {
            match (cell.ceiling, cell.ceiling_usable) {
                (Some(tokens), Some(usable)) => limit_token(tokens, usable, source, cell.action),
                _ => word_token(cell, source),
            }
        }
        Some(source) => word_token(cell, source),
    }
}

/// One nickname's entry in a mixed cell: its word, and for a learned
/// suspicion the same routing note a single-signal cell carries, without the
/// source tags. A learned output ceiling with routing authority reads as its
/// limit, with the fallback note while this nickname's action is
/// `route_away`; the ceiling is the lane's, read off `cell`.
fn nickname_word(n: &MatrixNicknameAction, cell: &MatrixCell) -> String {
    if n.evidence == Some(EVIDENCE_AUTHORITATIVE)
        && let (Some(tokens), Some(usable)) = (cell.ceiling, cell.ceiling_usable)
    {
        let (limit, fallback) = limit_words(tokens, usable);
        return if n.action == ACTION_ROUTE_AWAY {
            format!("{limit}{fallback}")
        } else {
            limit
        };
    }
    let (word, suspicion) = signal_word(n.evidence, n.layer, n.verdict);
    if !suspicion {
        return word.to_string();
    }
    match seed_word(n.action) {
        Some(seed) => format!("{word} routing unaffected; {seed}"),
        None => format!("{word} routing unaffected"),
    }
}

/// Whether `cell` is a single learned signal whose served action is a
/// withhold: with learning off, that withhold is the seed's.
fn is_unused_learned_withhold(cell: &MatrixCell) -> bool {
    cell.layer == Some(LAYER_LEARNED) && cell.action == ACTION_WITHHOLD && cell.source.is_some()
}

/// A learned signal learning-off leaves unused, over the seed's withhold.
fn unused_learned_token(cell: &MatrixCell) -> String {
    let (word, _) = signal_word(cell.evidence, cell.layer, cell.verdict);
    let source = cell.source.unwrap_or_default();
    let mut token = format!(
        "{word}[{source}] not in use; {WITHHELD_BY_DEFAULT}[{SOURCE_SEED}]->{}",
        cell.action
    );
    if cell.stale {
        token.push_str(" (stale)");
    }
    token
}

/// A learned output ceiling that holds routing authority, as the limit it
/// names: `limit <n> tokens[source]`, or `unusable limit[source]` for a
/// value below the floor. While the action demotes the target, a fallback
/// note follows: above the limit for a usable value, since a request within
/// it keeps the target in place, or whenever a limit is sent for an
/// unusable one. Any other action that is taken (a lapsed entry's
/// `reprobe`) shows as `->action`, with no fallback note.
fn limit_token(tokens: u32, usable: bool, source: &str, action: &str) -> String {
    let (limit, fallback) = limit_words(tokens, usable);
    let mut token = format!("{limit}[{source}]");
    if action == ACTION_ROUTE_AWAY {
        token.push_str(&fallback);
    } else if action != ACTION_NONE {
        token.push_str("->");
        token.push_str(action);
    }
    token
}

/// A learned output ceiling's words, `limit <n> tokens` or `unusable limit`,
/// and the fallback note, with its leading space, that follows them while
/// the action is `route_away`.
fn limit_words(tokens: u32, usable: bool) -> (String, String) {
    if usable {
        let limit = grouped(tokens);
        (
            format!("limit {limit} tokens"),
            format!(" may use fallback above {limit}"),
        )
    } else {
        (
            "unusable limit".to_string(),
            " may use fallback when a limit is sent".to_string(),
        )
    }
}

/// `n` in decimal with a comma between each group of three digits.
fn grouped(n: u32) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// A single-signal cell as `word[source]`, its action or suspicion note,
/// and its stale marker.
fn word_token(cell: &MatrixCell, source: &str) -> String {
    let (word, suspicion) = signal_word(cell.evidence, cell.layer, cell.verdict);
    let mut token = format!("{word}[{source}]");
    if suspicion {
        token.push_str(" routing unaffected");
        if let Some(seed) = seed_word(cell.action) {
            token.push_str(&format!("; {seed}[{SOURCE_SEED}]->{}", cell.action));
        }
    } else if cell.action != ACTION_NONE {
        token.push_str("->");
        token.push_str(cell.action);
    }
    if cell.stale {
        token.push_str(" (stale)");
    }
    token
}

/// The seed's word for the action it takes under a learned suspicion, or
/// `None` when no action is taken. A suspicion holds no routing opinion and
/// the seed is the only tier below the learned one, so any action on such a
/// cell is the seed's: a withhold, or the allow of a cleared seed.
fn seed_word(action: &str) -> Option<&'static str> {
    match action {
        ACTION_NONE => None,
        ACTION_WITHHOLD => Some(WITHHELD_BY_DEFAULT),
        _ => Some(VERDICT_CLEARED),
    }
}

/// The word a signal leads with, and whether it is an unconfirmed learned
/// suspicion. A learned signal reads its evidence strength; the shipped
/// seed's withhold reads as a default, since no provider refused the flag;
/// every other signal keeps its verdict token.
fn signal_word(
    evidence: Option<&'static str>,
    layer: Option<&'static str>,
    verdict: &'static str,
) -> (&'static str, bool) {
    match (evidence, layer) {
        (Some(EVIDENCE_PENDING), _) => ("suspected (1 observation)", true),
        (Some(EVIDENCE_ADVISORY), _) => ("possibly ignored", true),
        (Some(EVIDENCE_AUTHORITATIVE), _) => ("refused", false),
        (Some(EVIDENCE_VERIFIED), _) => ("verified", false),
        (None, Some(LAYER_SEED)) if verdict != VERDICT_CLEARED => (WITHHELD_BY_DEFAULT, false),
        _ => (verdict, false),
    }
}

/// The grid word for the shipped seed's withhold.
const WITHHELD_BY_DEFAULT: &str = "withheld by default";

/// The verdict token of a seed a seed-clear marker lifted.
const VERDICT_CLEARED: &str = routectl_core::capability::Verdict::Cleared.as_str();

/// The display layer token of the shipped beta seed.
const LAYER_SEED: &str = routectl_router::Layer::Seed.as_str();

/// The display layer token of the learned capability registry.
const LAYER_LEARNED: &str = routectl_router::Layer::Learned.as_str();

#[cfg(test)]
mod tests {
    use super::*;
    use routectl_usage::{UsageDb, open};
    use rusqlite::OpenFlags;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use tempfile::TempDir;

    /// A budget no read over these small fixtures comes near.
    const AMPLE_BUDGET: Duration = Duration::from_secs(30);

    fn fixed_now() -> OffsetDateTime {
        // 2026-06-11 (Thursday) 14:30, read in UTC.
        time::macros::datetime!(2026-06-11 14:30 UTC)
    }

    fn temp_db() -> (TempDir, PathBuf, UsageDb) {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("usage.db");
        let db = open(&path).expect("open");
        (dir, path, db)
    }

    fn config_for(path: &Path) -> Config {
        let mut config = Config::default();
        config.usage.db_path = path.to_path_buf();
        config
    }

    /// Insert a row carrying an optional would-trim candidate. `None` tokens
    /// records a request with no candidate (COUNT ignores it).
    fn insert_would_trim_row(db: &UsageDb, request_id: &str, ts_start: i64, tokens: Option<i64>) {
        db.conn()
            .execute(
                "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
                 requested_model, alias, stream, outcome, latency_ms, tool_count, \
                 msg_count, attempt_count, fallback_count, would_trim_tokens) \
                 VALUES (?1, ?1, ?2, 'openai', 'm', 'a', 0, 'ok', 0, 0, 0, 1, 0, ?3)",
                rusqlite::params![ts_start, request_id, tokens],
            )
            .expect("insert would-trim row");
    }

    #[test]
    fn panel_from_summary_preserves_every_field() {
        // Arrange: distinct values in every field so a mis-wired field shows.
        let summary = WouldTrimSummary {
            candidate_requests: 7,
            would_trim_tokens: 60_000,
            verdict_met: 3,
            verdict_unmet: 2,
            verdict_cold: 1,
            verdict_unpriced: 4,
        };

        // Act
        let panel = panel_from_summary(summary);

        // Assert
        assert_eq!(panel.candidate_requests, 7);
        assert_eq!(panel.would_trim_tokens, 60_000);
        assert_eq!(panel.verdict_met, 3);
        assert_eq!(panel.verdict_unmet, 2);
        assert_eq!(panel.verdict_cold, 1);
        assert_eq!(panel.verdict_unpriced, 4);
    }

    #[test]
    fn zero_summary_maps_to_zero_panel_and_renders_clean_line() {
        // Arrange + Act
        let panel = panel_from_summary(WouldTrimSummary::default());
        let rendered = render_would_trim_panel(&panel);

        // Assert: every field zero, and the clean no-opportunity line.
        assert_eq!(panel.candidate_requests, 0);
        assert_eq!(panel.would_trim_tokens, 0);
        assert_eq!(panel.verdict_met, 0);
        assert_eq!(panel.verdict_unmet, 0);
        assert_eq!(panel.verdict_cold, 0);
        assert_eq!(panel.verdict_unpriced, 0);
        assert!(rendered.contains("no would-trim opportunity"));
    }

    #[test]
    fn render_panel_with_candidates_shows_counts_and_remediation() {
        // Arrange
        let panel = WouldTrimPanel {
            candidate_requests: 5,
            would_trim_tokens: 42_000,
            verdict_met: 2,
            verdict_unmet: 1,
            verdict_cold: 1,
            verdict_unpriced: 1,
        };

        // Act
        let rendered = render_would_trim_panel(&panel);

        // Assert: counts, verdict breakdown, and the remediation hint. Tokens
        // render through the shared humanizer, matching the usage surface.
        assert!(rendered.contains("5 reqs"));
        assert!(rendered.contains("42K tokens"));
        assert!(rendered.contains("met=2 unmet=1 cold=1 unpriced=1"));
        assert!(rendered.contains("prompt-size --steady-state"));
    }

    #[test]
    fn compute_returns_none_for_missing_db() {
        // Arrange: a config pointing at a path with no DB file.
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("absent.db");
        let config = config_for(&path);

        // Act + Assert: NoData collapses to no panel, never an error.
        assert!(
            compute_would_trim_panel(&config, &LocalZone::utc(), fixed_now(), AMPLE_BUDGET)
                .is_none()
        );
    }

    #[test]
    fn compute_returns_none_for_unmigrated_db() {
        // Arrange: a DB whose schema predates this binary. Roll a freshly
        // seeded DB's user_version below the supported schema so the open
        // reports VersionTooOld.
        let (_dir, path, db) = temp_db();
        db.conn()
            .execute_batch("PRAGMA user_version = 1")
            .expect("roll version back");
        drop(db);

        // Act + Assert: VersionTooOld collapses to no panel, never an error.
        assert!(
            compute_would_trim_panel(
                &config_for(&path),
                &LocalZone::utc(),
                fixed_now(),
                AMPLE_BUDGET
            )
            .is_none()
        );
    }

    #[test]
    fn compute_summarizes_candidates_over_default_window() {
        // Arrange: two in-window candidates, one non-candidate, and one row
        // stamped AFTER `now` -- excluded by the default window's upper bound.
        let (_dir, path, db) = temp_db();
        let now = fixed_now();
        let now_ms = crate::local_time::unix_ms(now);
        insert_would_trim_row(&db, "w1", now_ms - 2_000, Some(40_000));
        insert_would_trim_row(&db, "w2", now_ms - 1_000, Some(20_000));
        insert_would_trim_row(&db, "plain", now_ms - 500, None);
        insert_would_trim_row(&db, "future", now_ms + 10_000, Some(99_000));
        drop(db);

        // Act
        let panel =
            compute_would_trim_panel(&config_for(&path), &LocalZone::utc(), now, AMPLE_BUDGET)
                .expect("panel");

        // Assert: the future candidate is excluded by the window's upper bound.
        assert_eq!(panel.candidate_requests, 2);
        assert_eq!(panel.would_trim_tokens, 60_000);
    }

    /// Seed `count` in-window candidates in one transaction: enough rows that
    /// the summary query runs past one progress callback of the deadline
    /// guard.
    fn seed_candidates(db: &UsageDb, now: OffsetDateTime, count: i64) {
        let now_ms = crate::local_time::unix_ms(now);
        db.conn().execute_batch("BEGIN").expect("begin");
        for i in 0..count {
            insert_would_trim_row(db, &format!("w{i}"), now_ms - 1_000 - i, Some(10));
        }
        db.conn().execute_batch("COMMIT").expect("commit");
    }

    /// The budget bounds the summary query: an exhausted budget omits the
    /// panel, and an ample one over the same ledger reads it.
    ///
    /// Mutation check: run the query on the bare connection instead of under
    /// the `DeadlineGuard` -> red on the zero-budget row.
    #[test]
    fn compute_omits_the_panel_when_the_read_budget_runs_out() {
        // Arrange
        let (_dir, path, db) = temp_db();
        let now = fixed_now();
        seed_candidates(&db, now, 5_000);
        drop(db);
        let config = config_for(&path);

        // Act
        let exhausted = compute_would_trim_panel(&config, &LocalZone::utc(), now, Duration::ZERO);
        let ample = compute_would_trim_panel(&config, &LocalZone::utc(), now, AMPLE_BUDGET);

        // Assert
        assert_eq!(exhausted, None, "a read past its deadline omits the panel");
        assert_eq!(ample.map(|p| p.candidate_requests), Some(5_000));
    }

    #[test]
    fn compute_leaves_db_file_byte_identical() {
        // Arrange: seed a candidate, then drop the writer so the DB is quiescent.
        let (_dir, path, db) = temp_db();
        let now = fixed_now();
        insert_would_trim_row(
            &db,
            "w1",
            crate::local_time::unix_ms(now) - 1_000,
            Some(30_000),
        );
        drop(db);
        let before = std::fs::read(&path).expect("read db before");

        // Act: the read-only compute must not touch the file.
        let panel =
            compute_would_trim_panel(&config_for(&path), &LocalZone::utc(), now, AMPLE_BUDGET)
                .expect("panel");

        // Assert: candidate seen, and the DB file is byte-for-byte unchanged.
        assert_eq!(panel.candidate_requests, 1);
        let after = std::fs::read(&path).expect("read db after");
        assert_eq!(
            before, after,
            "read-only compute must not mutate the db file"
        );
    }

    #[test]
    fn docs_cover_steady_state_flag_and_would_trim_fields() {
        // The docs absorb the would-trim documentation task: the offline flag
        // and every would_trim_* field must stay documented. include_str! also
        // makes a moved/renamed docs file a compile error.
        let docs = include_str!("../../../../docs/CONFIGURATION.md");
        assert!(docs.contains("`--steady-state`"), "flag not documented");
        assert!(
            docs.contains("`candidate_requests`"),
            "field not documented"
        );
        assert!(docs.contains("`would_trim_tokens`"), "field not documented");
        for verdict in ["`met`", "`unmet`", "`cold`", "`unpriced`"] {
            assert!(docs.contains(verdict), "verdict {verdict} not documented");
        }
    }

    #[test]
    fn compute_log_on_open_failure_carries_no_path() {
        use routectl_testkit::capture_events;

        // Arrange: point the usage path at a DIRECTORY so the open
        // fails with `OpenError::Open` -- whose Display embeds the path -- via
        // the catch-all `Err(e)` branch (not NoData / VersionTooOld).
        let dir = TempDir::new().expect("tempdir");
        let db_dir = dir.path().join("usage-as-a-dir");
        std::fs::create_dir(&db_dir).expect("create dir at db path");
        let secret_fragment = db_dir.to_string_lossy().into_owned();
        let config = config_for(&db_dir);

        // Act: capture the omission log emitted while computing the panel.
        let events = capture_events(|| {
            assert!(
                compute_would_trim_panel(&config, &LocalZone::utc(), fixed_now(), AMPLE_BUDGET)
                    .is_none()
            );
        });

        // Assert: the panel is omitted, exactly the path-free class is logged,
        // and no captured event (message OR any field) carries the DB path.
        let event = events
            .iter()
            .find(|e| e.message.contains("would-trim panel: usage db unavailable"))
            .expect("omission log emitted");
        assert_eq!(event.field("reason"), Some("open"));
        assert_no_event_carries(&events, &secret_fragment);
    }

    /// Assert no captured event's message or any field carries `fragment`.
    fn assert_no_event_carries(events: &[routectl_testkit::CapturedEvent], fragment: &str) {
        for e in events {
            assert!(
                !e.message.contains(fragment),
                "log message leaked the db path: {}",
                e.message
            );
            for (name, value) in &e.fields {
                assert!(
                    !value.contains(fragment),
                    "log field `{name}` leaked the db path: {value}"
                );
            }
        }
    }

    /// The `PRAGMA busy_timeout` a freshly opened read-only connection runs
    /// with, read from a healthy WAL DB so the bounds below track the usage
    /// crate's constants instead of copying them.
    fn busy_timeout_ms(db: &UsageDb) -> u64 {
        let ms: i64 = db
            .conn()
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .expect("read busy_timeout");
        u64::try_from(ms).expect("non-negative busy_timeout")
    }

    /// A connection that excludes every other connection from the DB until it
    /// drops. In WAL mode an ordinary write transaction never blocks a reader;
    /// `locking_mode = EXCLUSIVE` engaged on the first access keeps the
    /// wal-index private and holds the file lock, so a reader fails busy.
    fn exclusive_lock_holder(path: &Path) -> rusqlite::Connection {
        let holder = rusqlite::Connection::open(path).expect("open lock holder");
        holder
            .pragma_update(None, "locking_mode", "EXCLUSIVE")
            .expect("exclusive locking mode");
        holder
            .execute_batch("BEGIN EXCLUSIVE; SELECT COUNT(*) FROM requests;")
            .expect("take the exclusive lock");
        holder
    }

    #[test]
    fn compute_sheds_before_the_viewer_busy_timeout_while_the_db_is_locked() {
        // Arrange: a seeded WAL DB, every other connection dropped so the
        // holder can engage exclusive mode.
        let (_dir, path, db) = temp_db();
        let now = fixed_now();
        insert_would_trim_row(
            &db,
            "w1",
            crate::local_time::unix_ms(now) - 1_000,
            Some(30_000),
        );
        drop(db);
        let fastfail_ms = busy_timeout_ms(&open_readonly_fastfail(&path).expect("fastfail open"));
        let viewer_ms = busy_timeout_ms(&routectl_usage::open_readonly(&path).expect("open"));
        let bound = Duration::from_millis(viewer_ms / 2);
        assert!(
            Duration::from_millis(fastfail_ms) < bound && bound < Duration::from_millis(viewer_ms),
            "bound {bound:?} must sit between the fast-fail ({fastfail_ms}ms) and viewer \
             ({viewer_ms}ms) busy timeouts"
        );
        let holder = exclusive_lock_holder(&path);

        // Positive control: the holder really blocks a read-only reader.
        let probe = rusqlite::Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("probe open");
        probe
            .busy_timeout(Duration::ZERO)
            .expect("probe busy timeout");
        assert!(
            probe
                .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .is_err(),
            "fixture must block a reader while the holder is live"
        );
        drop(probe);

        // Act: compute on a worker so a wait on the lock surfaces as a timeout.
        let config = config_for(&path);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(compute_would_trim_panel(
                &config,
                &LocalZone::utc(),
                now,
                AMPLE_BUDGET,
            ));
        });
        let result = rx.recv_timeout(bound);

        // Assert: the panel is omitted inside the bound, then reads again
        // once the lock is released.
        let panel = result.unwrap_or_else(|_| panic!("panel did not shed within {bound:?}"));
        assert!(panel.is_none(), "a locked DB must omit the panel");
        drop(holder);
        let after =
            compute_would_trim_panel(&config_for(&path), &LocalZone::utc(), now, AMPLE_BUDGET)
                .expect("panel after unlock");
        assert_eq!(after.candidate_requests, 1);
    }

    #[test]
    fn compute_omits_a_non_wal_db_and_logs_only_the_error_class() {
        use routectl_testkit::capture_events;

        // Arrange: a seeded, current-schema DB switched back to the rollback
        // journal, so only the WAL check can refuse it.
        let (_dir, path, db) = temp_db();
        let now = fixed_now();
        insert_would_trim_row(
            &db,
            "w1",
            crate::local_time::unix_ms(now) - 1_000,
            Some(30_000),
        );
        drop(db);
        let raw = rusqlite::Connection::open(&path).expect("raw open");
        let mode: String = raw
            .pragma_update_and_check(None, "journal_mode", "DELETE", |r| r.get(0))
            .expect("leave wal");
        assert!(
            !mode.eq_ignore_ascii_case("wal"),
            "fixture must genuinely not be in WAL mode"
        );
        drop(raw);
        let secret_fragment = path.to_string_lossy().into_owned();
        let config = config_for(&path);

        // Act
        let events = capture_events(|| {
            assert!(
                compute_would_trim_panel(&config, &LocalZone::utc(), now, AMPLE_BUDGET).is_none()
            );
        });

        // Assert: exactly the path-free class is logged, and nothing carries
        // the DB path.
        let event = events
            .iter()
            .find(|e| e.message.contains("would-trim panel: usage db unavailable"))
            .expect("omission log emitted");
        assert_eq!(event.field("reason"), Some("not_wal"));
        assert_no_event_carries(&events, &secret_fragment);
    }

    fn matrix_panel(
        source: MatrixSource,
        replay: Option<MatrixReplaySummary>,
        warm: Option<MatrixWarm>,
    ) -> CapabilityMatrixPanel {
        CapabilityMatrixPanel {
            availability: MatrixAvailability::Empty,
            source,
            columns: Vec::new(),
            lanes: Vec::new(),
            replay,
            warm,
        }
    }

    #[test]
    fn resident_matrix_renders_source_and_warm_at_boot_line_without_replay() {
        let warm = MatrixWarm {
            outcome: "replayed".into(),
            class: None,
            summary: Some(MatrixReplaySummary {
                loaded_rows: 9,
                replayed: 6,
                skipped_owner: 3,
                ..MatrixReplaySummary::default()
            }),
        };

        let human =
            render_capability_matrix_panel(&matrix_panel(MatrixSource::Resident, None, Some(warm)));

        assert!(human.contains("  source: resident"), "{human}");
        assert!(
            human.contains(
                "  warm at boot: replayed; 9 rows read, 6 replayed; skipped: vocab=0 owner=3"
            ),
            "{human}"
        );
        assert!(
            !human.contains("replay: "),
            "a resident panel has no replay line: {human}"
        );
    }

    #[test]
    fn resident_matrix_warm_without_tally_renders_outcome_only() {
        let warm = MatrixWarm {
            outcome: "cold".into(),
            class: None,
            summary: None,
        };

        let human =
            render_capability_matrix_panel(&matrix_panel(MatrixSource::Resident, None, Some(warm)));

        assert!(human.contains("  warm at boot: cold\n"), "{human}");
    }

    #[test]
    fn unreadable_resident_warm_renders_its_failure_class() {
        let warm = MatrixWarm {
            outcome: "unreadable".into(),
            class: Some("open_failed".into()),
            summary: None,
        };

        let human =
            render_capability_matrix_panel(&matrix_panel(MatrixSource::Resident, None, Some(warm)));

        assert!(
            human.contains("  warm at boot: unreadable (open_failed)\n"),
            "{human}"
        );
    }

    /// The state line names the source's own fill: a resident registry is
    /// never described as replayed, and a resident unavailable is attributed
    /// to the boot warm while a replay's is not.
    #[test]
    fn matrix_state_line_is_worded_for_its_source() {
        let unavailable = MatrixAvailability::Unavailable { code: "unreadable" };
        let rows: [(&str, &MatrixAvailability, MatrixSource, &str); 4] = [
            (
                "resident_available",
                &MatrixAvailability::Available,
                MatrixSource::Resident,
                "learned registry resident; live/probe cells are current",
            ),
            (
                "replay_available",
                &MatrixAvailability::Available,
                MatrixSource::LedgerReplay,
                "learned registry replayed; live/probe cells are current",
            ),
            (
                "resident_unavailable",
                &unavailable,
                MatrixSource::Resident,
                "learned registry unavailable (unreadable) (boot warm); \
                 seed/override cells only",
            ),
            (
                "replay_unavailable",
                &unavailable,
                MatrixSource::LedgerReplay,
                "learned registry unavailable (unreadable); seed/override cells only",
            ),
        ];

        for (name, availability, source, expected) in rows {
            assert_eq!(
                matrix_state_line(availability, source),
                expected,
                "row {name}"
            );
        }
    }

    #[test]
    fn ledger_replay_matrix_renders_source_and_replay_without_warm_line() {
        let replay = MatrixReplaySummary {
            loaded_rows: 2,
            replayed: 2,
            ..MatrixReplaySummary::default()
        };

        let human = render_capability_matrix_panel(&matrix_panel(
            MatrixSource::LedgerReplay,
            Some(replay),
            None,
        ));

        assert!(human.contains("  source: ledger_replay"), "{human}");
        assert!(
            human.contains("  replay: 2 rows read, 2 replayed;"),
            "{human}"
        );
        assert!(!human.contains("warm at boot"), "{human}");
    }
}
