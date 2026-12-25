//! Doctor structured panels: the capability matrix human render.

use routectl_router::{
    ACTION_ADJUST, ACTION_MIXED, ACTION_NONE, ACTION_ROUTE_AWAY, ACTION_WITHHOLD,
    CapabilityMatrixPanel, EVIDENCE_ADVISORY, EVIDENCE_AUTHORITATIVE, EVIDENCE_PENDING,
    EVIDENCE_VERIFIED, MatrixAvailability, MatrixCell, MatrixNicknameAction, MatrixReplaySummary,
    MatrixSource, MatrixWarm, SOURCE_SEED, VERDICT_MIXED,
};

use super::text_table::render_table;

/// [`render_capability_matrix_panel_for`] with learning on.
#[cfg(test)]
pub(crate) fn render_capability_matrix_panel(panel: &CapabilityMatrixPanel) -> String {
    render_capability_matrix_panel_for(panel, false)
}

/// Render the capability matrix panel as a human block: a state line for
/// the learned source, a source line naming its origin, the boot warm line
/// for a resident panel, the replay tally when the replay ran, then an aligned lane-by-capability grid. Each lane renders as its
/// `provider_entry#upstream` key -- the exact string `capability purge`
/// accepts -- followed by its provider kind and the nicknames that map to
/// it. Empty and Unavailable render a distinct honest state line and still
/// show any config-derived (seed / override) cells. A lane the loaded config
/// no longer maps is marked `(unrouted)`.
/// With `is_learning_off`, a learned cell's withhold reads as the seed's.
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

/// [`cell_token_for`] with learning on.
#[cfg(test)]
pub(crate) fn cell_token(cell: &MatrixCell) -> String {
    cell_token_for(cell, false)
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
/// serialized DTO, not the compact human grid. With learning switched off
/// (`is_learning_off`), a learned cell holds no routing opinion, so a
/// `withhold` on it is the seed's: the learned word says ` not in use` and
/// the seed's withhold is named after `; ` (`refused[live] not in use;
/// withheld by default[seed]->withhold`).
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

/// [`cell_token_for`] without the learned value.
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
/// limit, with the [`limit_note`] of this nickname's action; the ceiling is the
/// lane's, read off `cell`.
fn nickname_word(n: &MatrixNicknameAction, cell: &MatrixCell) -> String {
    if n.evidence == Some(EVIDENCE_AUTHORITATIVE)
        && let (Some(tokens), Some(usable)) = (cell.ceiling, cell.ceiling_usable)
    {
        let limit = limit_words(tokens, usable);
        return match limit_note(tokens, usable, n.action) {
            Some(note) => format!("{limit} {note}"),
            None => limit,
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
/// value below the floor, then its [`limit_note`]. An action that is taken
/// and has no note (a lapsed entry's `reprobe`) shows as `->action`.
fn limit_token(tokens: u32, usable: bool, source: &str, action: &str) -> String {
    let limit = limit_words(tokens, usable);
    let note = limit_note(tokens, usable, action);
    let mut token = format!("{limit}[{source}]");
    if let Some(note) = note {
        token.push(' ');
        token.push_str(&note);
    } else if action != ACTION_NONE {
        token.push_str("->");
        token.push_str(action);
    }
    token
}

/// A learned output ceiling's words: `limit <n> tokens` or `unusable limit`.
fn limit_words(tokens: u32, usable: bool) -> String {
    if usable {
        format!("limit {} tokens", grouped(tokens))
    } else {
        "unusable limit".to_string()
    }
}

/// What a request meets at a learned output ceiling, for the actions that have
/// words for it. `adjust` lowers a higher limit and keeps the target.
/// `route_away` demotes the target: for a limit above a usable value, since a
/// request within it keeps the target in place, or whenever a limit is sent
/// for an unusable one.
fn limit_note(tokens: u32, usable: bool, action: &str) -> Option<String> {
    match (action, usable) {
        (ACTION_ADJUST, true) => Some(format!(
            "higher limits are normally lowered to {}",
            grouped(tokens)
        )),
        (ACTION_ROUTE_AWAY, true) => Some(format!("may use fallback above {}", grouped(tokens))),
        (ACTION_ROUTE_AWAY, false) => Some("may use fallback when a limit is sent".to_string()),
        _ => None,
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
