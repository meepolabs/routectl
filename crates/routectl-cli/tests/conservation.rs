//! Wire-conservation driver: captured ingress vs captured outgoing.
//!
//! The normal tests walk only the COMMITTED driver corpus under
//! `tests/fixtures/driver/` and adjudicate each fixture's
//! `ingress_request.json` against its `outgoing_request.json` through the
//! lane class and the exception table. No routectl code re-runs here: both
//! files came from the same real request, so the comparison is pure data.
//! Which driver lanes GATE comes from the committed gated-lane list, not
//! from mere presence under the root.
//!
//! The driver corpus is tracked, so every checkout walks it. A driver root
//! that holds no entry at all still emits [`NO_DRIVER_CORPUS`], the one
//! greppable line that says the gating half of this leg walked nothing.
//!
//! The per-contributor live-box captures under `tests/fixtures/captured/`
//! never reach a normal test: their bodies are real prompt traffic,
//! report-only, and a contributor's private data must not move this
//! binary's verdict. `conservation_over_the_private_corpus` adjudicates
//! them as an ignored diagnostic run by exact name, ending in one of
//! UNAVAILABLE, UNUSABLE, DIFFERENCE, or a pass line with counts.
//!
//! Output is BOUNDED, because a captured body is the operator's real
//! traffic. A private fixture is named by its position and length only,
//! a divergence by its kind and a path of recognized protocol keys, plus
//! counts. A value prints only when it is a protocol value the vocabulary
//! lists at that position.

mod common;

use std::path::Path;

use common::replay::{
    BaselineEntry, ConservationRun, CorpusSlice, DiagnosticOutcome, Fixture, GatedLanes,
    LoadedCorpus, Verdict, adjudicate, current_meta, discover_driver_fixtures, driver_root,
    load_private_corpus, make_conserved, plant_driver_case, plant_fixture,
    plant_unloadable_driver_case, read_translation_baseline, resolve_gated_lanes,
    write_required_files,
};

/// The one line a checkout with no driver fixtures must print.
///
/// The driver corpus is tracked, so this line means a broken checkout or
/// a deleted corpus. A leg that proves nothing must SAY it proves
/// nothing: a bare green test result over an empty corpus is
/// indistinguishable from a real gate, and the whole point of this
/// harness is that the distinction stays visible.
///
/// Keyed on the ENTRIES WALKED rather than on the fixtures LOADED, and
/// the difference is the whole point: a corpus of present-but-unloadable
/// fixtures loads zero and is the opposite of absent. Reporting it as
/// "no driver corpus in this checkout" would hand the loudest state on
/// disk the quietest line, and CI greps for exactly this line.
const NO_DRIVER_CORPUS: &str = "conservation: NOT RUN (no driver corpus in this checkout)";

/// One root's loaded state.
struct LoadedRoot {
    label: &'static str,
    fixtures: Vec<Fixture>,
    unloadable: usize,
    gateable: bool,
    /// Set when the root itself is absent, so the run can degrade loudly
    /// instead of silently walking nothing.
    absent: Option<String>,
}

/// The driver root, ALWAYS walked at driver depth (`<lane>/<leaf>`, two
/// levels) and ALWAYS gateable. Both the production path and the
/// planted-corpus tests go through this function, so the pairing of root
/// to walk depth is fixed in one place.
fn driver_root_loaded(root: &Path) -> LoadedRoot {
    let label = "driver";
    if !root.exists() {
        return LoadedRoot {
            label,
            fixtures: Vec::new(),
            unloadable: 0,
            gateable: true,
            absent: Some(format!("{label} fixture root is not present")),
        };
    }
    match discover_driver_fixtures(root) {
        Ok(corpus) => LoadedRoot {
            label,
            fixtures: corpus.fixtures,
            unloadable: corpus.skipped,
            gateable: true,
            absent: None,
        },
        // A filesystem-level failure reading a root that EXISTS is not a
        // thin corpus, it is an unknown corpus -- and an unknown corpus
        // cannot be reported as clean.
        Err(e) => panic!(
            "failed to walk the {label} fixture root {}: {e}",
            root.display()
        ),
    }
}

/// The live-box corpus as a root, NEVER gateable: its bodies are
/// real prompt traffic, report-only whatever the gated-lane list says.
/// Takes an already-opened corpus, so a root that cannot be opened never
/// reaches this point (see [`private_conservation_at`]).
fn live_box_root_loaded(corpus: LoadedCorpus) -> LoadedRoot {
    LoadedRoot {
        label: "live-box",
        fixtures: corpus.fixtures,
        unloadable: corpus.skipped,
        gateable: false,
        absent: None,
    }
}

/// The committed gated-lane list and translation baseline, both read fail
/// closed.
fn committed_inputs() -> (GatedLanes, Vec<BaselineEntry>) {
    let gated = match resolve_gated_lanes() {
        Ok(lanes) => lanes,
        // Fail closed: an unreadable list leaves the gated set UNKNOWN,
        // and an unknown gated set cannot adjudicate coverage. Only the
        // deliberately-empty state resolves to "no lane gated", and the
        // harness's reader is what draws that distinction.
        Err(e) => panic!("cannot resolve the gated-lane list: {e}"),
    };
    let baseline = match read_translation_baseline() {
        Ok(entries) => entries,
        Err(e) => panic!("cannot read the translation-lane baseline: {e}"),
    };
    (gated, baseline)
}

fn run_conservation() -> ConservationRun {
    let (gated, baseline) = committed_inputs();
    let roots = [driver_root_loaded(&driver_root())];
    adjudicate_roots(&roots, &gated, &baseline)
}

/// Adjudicate the private live-box corpus at `root` and classify the run.
///
/// The root is opened through the private-corpus loader first, so an
/// absent root, a regular file, or an unreadable directory ends as
/// UNAVAILABLE rather than as a walk panic. The corpus is never gateable,
/// so every non-gateable lane rule applies in full: a populated lane fails
/// on any unexplained divergence and on any exception it never exercised.
fn private_conservation_at(root: &Path) -> DiagnosticOutcome {
    let (lines, outcome) = private_conservation_report(root);
    for line in lines {
        eprintln!("{line}");
    }
    outcome
}

/// The lines [`private_conservation_at`] prints, and its outcome. The
/// lines are the run's bounded summary without the committed run's
/// verdict line: the private run's verdict is the outcome's prefix, and
/// an internal `PASS` printed ahead of an `UNUSABLE` would contradict it.
fn private_conservation_report(root: &Path) -> (Vec<String>, DiagnosticOutcome) {
    let corpus = match load_private_corpus(root) {
        Ok(corpus) => corpus,
        Err(unavailable) => return (Vec::new(), unavailable.into()),
    };
    let loaded = corpus.fixtures.len();
    let live_box = live_box_root_loaded(corpus);
    let (gated, baseline) = committed_inputs();
    let run = adjudicate(
        &[CorpusSlice {
            label: live_box.label,
            fixtures: &live_box.fixtures,
            unloadable: live_box.unloadable,
            gateable: live_box.gateable,
        }],
        &gated,
        &baseline,
    );
    (run.summary_lines(), run.into_outcome(loaded))
}

/// Adjudicate already-walked roots. Split out from [`run_conservation`]
/// so a test can drive the whole path -- walk, note, adjudication --
/// over a PLANTED corpus. Asserting `driver_corpus_note` alone proves
/// only that a function returns what it was handed.
fn adjudicate_roots(
    roots: &[LoadedRoot],
    gated: &common::replay::GatedLanes,
    baseline: &[common::replay::BaselineEntry],
) -> ConservationRun {
    for root in roots {
        if let Some(note) = &root.absent {
            eprintln!("conservation: {note}");
        }
    }
    if let Some(note) = driver_corpus_note(driver_entries_walked(roots)) {
        eprintln!("{note}");
    }
    let slices: Vec<CorpusSlice<'_>> = roots
        .iter()
        .map(|root| CorpusSlice {
            label: root.label,
            fixtures: &root.fixtures,
            unloadable: root.unloadable,
            gateable: root.gateable,
        })
        .collect();

    let run = adjudicate(&slices, gated, baseline);
    for line in run.report_lines() {
        eprintln!("{line}");
    }
    run
}

/// Entries WALKED under the gateable (driver) roots: loaded plus
/// present-but-unloadable. Not `fixtures.len()` -- see
/// [`NO_DRIVER_CORPUS`].
fn driver_entries_walked(roots: &[LoadedRoot]) -> usize {
    roots
        .iter()
        .filter(|root| root.gateable)
        .map(|root| root.fixtures.len() + root.unloadable)
        .sum()
}

/// [`NO_DRIVER_CORPUS`] when the driver roots held no entry at all,
/// `None` otherwise. A separate function so the emptiness rule is
/// asserted directly rather than through stderr scraping.
const fn driver_corpus_note(driver_entries: usize) -> Option<&'static str> {
    if driver_entries == 0 {
        Some(NO_DRIVER_CORPUS)
    } else {
        None
    }
}

/// Walk a PLANTED driver root through the same `driver_root_loaded` the
/// committed run uses, and adjudicate it.
fn planted_driver_run(root: &Path) -> (ConservationRun, Option<&'static str>) {
    // The SAME helper the production path uses, so this test covers the
    // real pairing rather than re-asserting a pairing it chose itself.
    let roots = [driver_root_loaded(root)];
    let note = driver_corpus_note(driver_entries_walked(&roots));
    let gated = resolve_gated_lanes().expect("the committed gated-lane list must resolve");
    let baseline = read_translation_baseline().expect("the committed baseline must read");
    (adjudicate_roots(&roots, &gated, &baseline), note)
}

/// The named-skip line tracks what the walk actually FOUND, over a real
/// corpus rather than over `driver_corpus_note` in isolation.
///
/// Three states, and the middle one is the reason this test replaced a
/// predecessor that only called the note function with 0 and 1: an
/// EMPTY corpus is not run, a corpus of one PRESENT-BUT-UNLOADABLE
/// fixture is a broken corpus that must not claim absence, and a
/// populated corpus withholds the line and asserts.
#[test]
fn the_not_run_line_tracks_what_the_driver_walk_found() {
    // Arrange / Act / Assert: empty root.
    let empty = tempfile::tempdir().unwrap();
    let (empty_run, empty_note) = planted_driver_run(empty.path());
    assert_eq!(empty_note, Some(NO_DRIVER_CORPUS));
    assert_eq!(empty_run.asserted(), 0);

    // Present but unloadable: the line is WITHHELD -- a broken corpus is
    // the opposite of an absent one -- and nothing is asserted either,
    // so the withheld line is not standing in for a pass.
    let broken = tempfile::tempdir().unwrap();
    plant_unloadable_driver_case(broken.path(), "anthropic-api", "plain-turn-01");
    let (broken_run, broken_note) = planted_driver_run(broken.path());
    assert_eq!(
        broken_note, None,
        "a present-but-unloadable driver fixture reported as `no driver corpus`",
    );
    assert_eq!(broken_run.unloadable, 1);
    assert_eq!(broken_run.asserted(), 0);

    // Populated: the line is withheld AND the run adjudicates something.
    // This is the positive control the check needs -- `asserted` off zero
    // over a real walk, which no assertion on `driver_corpus_note` alone
    // can produce.
    let populated = tempfile::tempdir().unwrap();
    let case = plant_driver_case(populated.path(), "anthropic-api", "plain-turn-01");
    make_conserved(&case);
    let (populated_run, populated_note) = planted_driver_run(populated.path());
    assert_eq!(populated_note, None);
    assert_eq!(
        populated_run.asserted(),
        1,
        "a valid fixture two levels deep did not reach adjudication",
    );
    // `make_conserved` above is what makes this fixture actually conserved,
    // and THIS is what makes that call load-bearing: `asserted` counts every
    // fixture that reached the comparator, divergent or not, so reachability
    // alone cannot tell a conserved fixture from a diverging one. Paired with
    // the divergent control below.
    assert_eq!(
        populated_run
            .lanes
            .iter()
            .map(|lane| lane.unexplained)
            .sum::<usize>(),
        0,
        "a conserved fixture must leave no unexplained divergence",
    );

    // DIVERGENT CONTROL for the assertion above: the same plant WITHOUT
    // make_conserved diverges, so the zero-unexplained claim is a real
    // measurement rather than a property of the harness.
    let divergent = tempfile::tempdir().unwrap();
    plant_driver_case(divergent.path(), "anthropic-api", "plain-turn-01");
    let (divergent_run, _) = planted_driver_run(divergent.path());
    assert!(
        divergent_run
            .lanes
            .iter()
            .map(|lane| lane.unexplained)
            .sum::<usize>()
            > 0,
        "the unconserved plant must diverge, or the conserved assertion above \
         is satisfied by a harness that never compares bodies",
    );
}

/// A single conserved driver case -- the shape the first committed
/// fixture has -- reaches adjudication and does NOT indict the exception
/// table.
///
/// Over a real walk, not over the scoping helper in isolation: the walk is
/// what puts `asserted` above zero, and it is `asserted > 0` that arms the
/// unexercised-exception rule at all. Before the two-level walk landed,
/// this fixture never loaded, so the same assertion would have passed
/// without the rule ever being reached -- a green that proved nothing.
///
/// The zero-hit precondition is asserted rather than assumed: a plain
/// base-url turn sends no system turn, leaves thinking off, and names a
/// model whose alias needs no suffix, so every anthropic entry is
/// unreachable from it. If some later change made one of them fire here,
/// this test would still pass while proving nothing about the scoping, so
/// the zeros are checked first.
#[test]
fn one_conserved_driver_case_adjudicates_without_indicting_the_exception_table() {
    let populated = tempfile::tempdir().unwrap();
    let case = plant_driver_case(populated.path(), "anthropic-api", "plain-turn-01");
    make_conserved(&case);

    let (run, _) = planted_driver_run(populated.path());

    assert_eq!(
        run.asserted(),
        1,
        "the planted case must reach adjudication"
    );
    assert!(
        run.exception_hits.iter().all(|hit| hit.hits == 0),
        "this case is meant to exercise NO exception; the scoping assertion below \
         is vacuous otherwise: {:?}",
        run.exception_hits,
    );
    assert!(
        !run.failures
            .iter()
            .any(|failure| failure.contains("zero divergences")),
        "a one-case gateable slice indicted the exception table: {:?}",
        run.failures,
    );
    assert_ne!(
        run.verdict(),
        Verdict::Fail,
        "{} conservation failure(s):\n  - {}",
        run.failures.len(),
        run.failures.join("\n  - "),
    );
}

/// Fixtures adjudicated across every lane of the committed driver corpus.
#[test]
fn conservation_over_the_committed_corpus() {
    let run = run_conservation();

    assert_ne!(
        run.verdict(),
        Verdict::Fail,
        "{} conservation failure(s):\n  - {}",
        run.failures.len(),
        run.failures.join("\n  - "),
    );
}

#[test]
#[ignore = "reads the private captured corpus; see docs/DEVELOPMENT.md \"Explicit runs\""]
fn conservation_over_the_private_corpus() {
    private_conservation_at(&common::replay::local_root())
        .conclude("conservation_over_the_private_corpus");
}

#[test]
fn an_absent_private_root_is_unavailable() {
    let tmp = tempfile::tempdir().unwrap();

    let outcome = private_conservation_at(&tmp.path().join("captured"));

    assert_eq!(outcome.prefix(), "UNAVAILABLE", "{}", outcome.report("t"));
}

#[test]
fn a_regular_file_private_root_is_unavailable_rather_than_a_walk_panic() {
    let tmp = tempfile::tempdir().unwrap();
    let file_root = tmp.path().join("captured");
    std::fs::write(&file_root, b"not a directory").unwrap();

    let outcome = private_conservation_at(&file_root);

    assert_eq!(outcome.prefix(), "UNAVAILABLE", "{}", outcome.report("t"));
}

#[test]
fn an_empty_private_root_is_unusable() {
    let tmp = tempfile::tempdir().unwrap();

    let outcome = private_conservation_at(tmp.path());

    assert_eq!(outcome.prefix(), "UNUSABLE", "{}", outcome.report("t"));
}

#[test]
fn a_private_root_of_only_unloadable_entries_is_unusable() {
    let tmp = tempfile::tempdir().unwrap();
    let broken = tmp.path().join("req-unloadable");
    plant_fixture(&broken);
    std::fs::remove_file(broken.join(common::replay::loader::META_JSON)).unwrap();

    let outcome = private_conservation_at(tmp.path());

    let DiagnosticOutcome::Unusable(counts) = &outcome else {
        panic!("expected UNUSABLE, got {}", outcome.report("t"));
    };
    assert_eq!((counts.loaded, counts.unloadable), (0, 1));
}

/// The private run prints no internal verdict line: its verdict is the
/// outcome. The control is the same run's committed-style report, which
/// does end in one, so the absence is the private path's choice and not
/// an empty run.
#[test]
fn the_private_run_prints_no_internal_verdict_line() {
    let tmp = tempfile::tempdir().unwrap();
    let broken = tmp.path().join("req-unloadable");
    plant_fixture(&broken);
    std::fs::remove_file(broken.join(common::replay::loader::META_JSON)).unwrap();
    let (gated, baseline) = committed_inputs();
    let control = adjudicate(
        &[CorpusSlice {
            label: "live-box",
            fixtures: &[],
            unloadable: 1,
            gateable: false,
        }],
        &gated,
        &baseline,
    )
    .report_lines();
    let is_verdict = |l: &String| {
        [
            "conservation: PASS",
            "conservation: FAIL",
            "conservation: DEGRADED",
        ]
        .contains(&l.as_str())
    };
    assert!(
        control.iter().any(is_verdict),
        "control: the full report ends in a verdict: {control:?}"
    );

    let (lines, outcome) = private_conservation_report(tmp.path());

    assert_eq!(outcome.prefix(), "UNUSABLE", "{}", outcome.report("t"));
    assert!(
        lines
            .iter()
            .any(|l| l == "conservation: unloadable entries 1"),
        "the bounded summary still prints: {lines:?}"
    );
    assert!(!lines.iter().any(is_verdict), "{lines:?}");
}

#[test]
fn an_unconserved_private_fixture_is_a_difference() {
    let tmp = tempfile::tempdir().unwrap();
    plant_fixture(&tmp.path().join("0190c3a2-7b1e-7cc0-9e1f-0a3b5c7d9e11"));

    let (lines, outcome) = private_conservation_report(tmp.path());

    let DiagnosticOutcome::Difference { counts, failures } = &outcome else {
        panic!("expected DIFFERENCE, got {}", outcome.report("t"));
    };
    assert_eq!(counts.asserted, 1);
    assert!(
        failures
            .iter()
            .any(|f| f.contains("fixture `<fixture #1 len=36>`") && f.contains("unexplained")),
        "the unexplained divergence must be among the failures: {failures:?}",
    );
    let report = outcome.report("t");
    assert!(!report.contains("0190c3a2"), "{report}");
    assert!(!lines.iter().any(|l| l.contains("0190c3a2")), "{lines:?}");
}

/// The case_id of the committed tool-loop capture the mcp tool-rename
/// entry was measured on.
const TOOL_LOOP_CASE: &str = "tools-multiturn-01";

/// Tool NAME divergences the tool-loop capture carries: one per custom
/// tool declaration in its `tools[]` array plus the resent `tool_use` that
/// references one of them.
///
/// EXACT, and re-derivable rather than remembered: the capture declares 24
/// custom tools (none of them an Anthropic native builtin, which the
/// producer skips) and resends one `tool_use`, and the rename walks every
/// declaration plus that reference. Not 24 and not 26 -- a count that moved
/// means either the capture changed or the entry's path predicate started
/// reaching somewhere the producer does not write, and both are review
/// moments rather than numbers to update.
const TOOL_LOOP_NAME_DIVERGENCES: usize = 25;

/// CONTROL 1: the motivating capture. The mcp tool-rename entry explains
/// EXACTLY its name divergences and the fixture adjudicates with
/// `unexplained == 0`.
///
/// Scoped to the one fixture rather than to the whole driver corpus so the
/// count stays attributable: a second tool-using capture would move a
/// corpus-wide total while proving nothing new about this entry.
#[test]
fn the_tool_loop_capture_has_every_name_divergence_explained_and_no_other() {
    let root = driver_root();
    let corpus = match discover_driver_fixtures(&root) {
        Ok(corpus) => corpus,
        Err(e) => panic!("the driver root {} must walk: {e}", root.display()),
    };
    let Some(tool_loop) = corpus
        .fixtures
        .iter()
        .find(|fixture| fixture.meta.case_id == TOOL_LOOP_CASE)
        .cloned()
    else {
        eprintln!(
            "conservation: driver root `{}` holds no `{TOOL_LOOP_CASE}` case; the \
             tool-rename measurement is SKIPPED.",
            root.display(),
        );
        return;
    };

    let gated = resolve_gated_lanes().expect("the committed gated-lane list must resolve");
    let baseline = read_translation_baseline().expect("the committed baseline must read");
    let fixtures = [tool_loop];
    let run = adjudicate(
        &[CorpusSlice {
            label: "driver",
            fixtures: &fixtures,
            unloadable: 0,
            gateable: true,
        }],
        &gated,
        &baseline,
    );
    for line in run.report_lines() {
        eprintln!("{line}");
    }

    let hits = run
        .exception_hits
        .iter()
        .find(|hit| hit.id == "mcp-tool-name-prefixed")
        .expect("the entry must be in the table")
        .hits;
    assert_eq!(
        hits, TOOL_LOOP_NAME_DIVERGENCES,
        "the entry must explain exactly the capture's tool-name divergences: {:?}",
        run.failures,
    );
    assert_eq!(
        run.lanes.iter().map(|lane| lane.unexplained).sum::<usize>(),
        0,
        "every divergence on this capture is an explained transform: {:?}",
        run.failures,
    );
    assert_eq!(run.verdict(), Verdict::Pass, "{:?}", run.failures);
}

/// Every fixture in the COMMITTED driver corpus pins a non-empty
/// `ingress_kind` and a non-empty `wire_pattern`.
///
/// `ingress_kind` matters because this harness SKIPS a fixture whose
/// value is empty, and on a gated lane a skip turns the gate red for zero
/// coverage -- a symptom that reads as unrelated to the lost token.
/// `wire_pattern` matters because it is the claim the capture rig's
/// promotion gate verifies against the captured bytes: an empty one is a
/// fixture that reached the corpus with nothing to verify.
///
/// Every committed fixture's client-minted `device_id` is DISTINCT.
///
/// The runner gives each driven client a fresh `HOME`, so the client mints a
/// new machine identity per run and the value is ephemeral rather than host
/// identity -- which is why the scrub gate has no class for it and could not
/// have one: a 64-hex value under a neutral key matches nothing.
///
/// That makes this an invariant no gate defends. A rig regression that stopped
/// resetting `HOME` would make the id STABLE across captures, silently
/// correlating every future fixture to one machine, and the corpus is public.
/// Measuring it by hand once proves today's state; asserting it keeps proving
/// it. Distinctness is the observable proxy for "the reset happened".
#[test]
fn committed_driver_fixtures_carry_pairwise_distinct_device_ids() {
    let root = driver_root();
    let corpus = match discover_driver_fixtures(&root) {
        Ok(corpus) => corpus,
        Err(e) => panic!("the driver root {} must walk: {e}", root.display()),
    };
    if corpus.fixtures.is_empty() {
        eprintln!(
            "conservation: driver root `{}` holds no loadable fixture; the device-id \
             distinctness assertion is SKIPPED.",
            root.display(),
        );
        return;
    }

    // `metadata.user_id` is a JSON STRING holding nested JSON, not an object --
    // reading it as an object silently yields nothing and the assertion passes
    // on every fixture. Parse the inner document.
    let mut seen: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    let mut without = Vec::new();
    for fixture in &corpus.fixtures {
        let raw = fixture.ingress_request["metadata"]["user_id"].as_str();
        let Some(inner) = raw.and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        else {
            without.push(fixture.name.clone());
            continue;
        };
        match inner["device_id"].as_str() {
            Some(id) if !id.is_empty() => {
                seen.entry(id.to_string())
                    .or_default()
                    .push(fixture.name.clone());
            }
            _ => without.push(fixture.name.clone()),
        }
    }

    // A corpus where NO fixture carries the field would make the distinctness
    // check vacuous, so the presence half is asserted first.
    assert!(
        !seen.is_empty(),
        "no committed fixture carries a metadata.user_id.device_id, so the distinctness \
         assertion below proves nothing; fixtures without one: {without:?}",
    );

    let shared = shared_device_ids(&seen);
    assert!(
        shared.is_empty(),
        "committed driver fixtures SHARE a client device_id, so the runner stopped minting a \
         fresh client identity per run and the corpus now correlates to one machine: {shared:?}",
    );
}

/// The distinctness predicate, extracted so a planted control can exercise it.
///
/// Without this split the assertion above is VACUOUS: today's corpus holds no
/// duplicate, so disabling the check leaves it green. Measured that directly --
/// widening the comparison to `> 99` did not fail. A predicate that cannot be
/// shown to fire is not a check.
fn shared_device_ids(
    seen: &std::collections::BTreeMap<String, Vec<String>>,
) -> Vec<(String, Vec<String>)> {
    seen.iter()
        .filter(|(_, users)| users.len() > 1)
        .map(|(id, users)| (id.clone(), users.clone()))
        .collect()
}

/// PAIRED CONTROL for the distinctness assertion: two fixtures sharing one
/// device_id must be reported, and distinct ones must not.
#[test]
fn the_device_id_predicate_reports_a_shared_id_and_accepts_distinct_ones() {
    use std::collections::BTreeMap;

    let mut duplicated: BTreeMap<String, Vec<String>> = BTreeMap::new();
    duplicated.insert("aaaa".into(), vec!["case-one".into(), "case-two".into()]);
    duplicated.insert("bbbb".into(), vec!["case-three".into()]);
    let flagged = shared_device_ids(&duplicated);
    assert_eq!(
        flagged.len(),
        1,
        "the shared id must be reported exactly once: {flagged:?}",
    );
    assert_eq!(
        flagged[0].0, "aaaa",
        "the reported id must be the shared one"
    );
    assert_eq!(
        flagged[0].1,
        vec!["case-one".to_string(), "case-two".to_string()],
        "the report must name every fixture sharing the id, so a reader can act on it",
    );

    let mut all_distinct: BTreeMap<String, Vec<String>> = BTreeMap::new();
    all_distinct.insert("aaaa".into(), vec!["case-one".into()]);
    all_distinct.insert("bbbb".into(), vec!["case-two".into()]);
    assert!(
        shared_device_ids(&all_distinct).is_empty(),
        "a corpus of distinct ids must report nothing, or the predicate flags everything",
    );
}

/// Stated over the whole corpus rather than against one named case: a
/// per-fixture assertion is a special case that the general rule covers,
/// and it would go on passing while a second fixture landed unpinned.
#[test]
fn every_committed_driver_fixture_pins_its_ingress_kind_and_wire_pattern() {
    let root = driver_root();
    let corpus = match discover_driver_fixtures(&root) {
        Ok(corpus) => corpus,
        Err(e) => panic!("the driver root {} must walk: {e}", root.display()),
    };
    if corpus.fixtures.is_empty() {
        eprintln!(
            "conservation: driver root `{}` holds no loadable fixture; the pinned-metadata \
             assertion is SKIPPED.",
            root.display(),
        );
        return;
    }

    let unpinned: Vec<String> = corpus
        .fixtures
        .iter()
        .filter(|fixture| fixture.meta.ingress_kind.is_empty())
        .map(|fixture| fixture.name.clone())
        .collect();
    assert!(
        unpinned.is_empty(),
        "committed driver fixture(s) pin no ingress_kind, so this harness skips them and a \
         gated lane goes red for zero coverage: {unpinned:?}",
    );

    let unclaimed: Vec<String> = corpus
        .fixtures
        .iter()
        .filter(|fixture| fixture.meta.wire_pattern.is_empty())
        .map(|fixture| fixture.name.clone())
        .collect();
    assert!(
        unclaimed.is_empty(),
        "committed driver fixture(s) record no wire_pattern, so nothing verified what shape \
         they carry: {unclaimed:?}",
    );
}

/// The COMMITTED corpus still LOADS. That is the whole corpus-wide claim,
/// and it is deliberately not an assertion about `client.binary_version`.
///
/// The predecessor asserted that NO committed fixture carried the key,
/// which is a snapshot wearing a control's clothes: an absence assertion
/// over a GROWING corpus breaks on the first capture that carries the key,
/// and "update the number" would make it a snapshot that must be edited
/// whenever reality moves. The property actually wanted is a LOADER
/// property -- the loader tolerates the key's presence AND its absence --
/// and that lives on planted fixtures, where both states can be
/// constructed. See `the_loader_tolerates_the_binary_client_version_key_either_way`.
///
/// What survives here is the genuine corpus invariant: `skipped == 0`. A
/// required-field bump is what that catches, and a required field is a
/// major fixture-format bump which under the committed-corpus regime
/// orphans every contributed cell whose session cannot be re-driven.
///
/// The corpus now records a binary-side version on every fixture, and the
/// key-absent path is covered by
/// `the_loader_tolerates_the_binary_client_version_key_either_way`.
///
/// The absent-corpus skip keys on ENTRIES WALKED, not on fixtures LOADED.
/// Keying on the loaded count would make this test SKIP in exactly the
/// state it exists to catch: a required field stops every fixture loading,
/// which leaves the loaded set empty and reads as "no corpus here".
#[test]
fn the_committed_corpus_loads() {
    let root = driver_root();
    let corpus = match discover_driver_fixtures(&root) {
        Ok(corpus) => corpus,
        Err(e) => panic!("the driver root {} must walk: {e}", root.display()),
    };
    let walked = corpus.fixtures.len() + corpus.skipped;
    if walked == 0 {
        eprintln!(
            "conservation: driver root `{}` holds no fixture entry at all; the \
             corpus-loads assertion is SKIPPED.",
            root.display(),
        );
        return;
    }

    assert_eq!(
        corpus.skipped,
        0,
        "the committed corpus must load: a fixture that stopped loading means a field \
         became required -- a major fixture-format bump that orphans contributed cells. \
         {walked} entr(ies) walked, {} loaded",
        corpus.fixtures.len(),
    );

    // The wire-side value is what every fixture carries, whatever its
    // binary-side state, so it is the positive control that the loader
    // populated `client` at all rather than returning an empty struct.
    for fixture in &corpus.fixtures {
        assert!(
            !fixture.meta.client.version.is_empty(),
            "committed fixture `{}` carries no wire-side client.version, so nothing here \
             proves the loader populated `client`",
            fixture.name,
        );
    }
}

/// The LOADER property the corpus-wide absence assertion was standing in
/// for: `client.binary_version` is additive, so a fixture WITH the key and
/// a fixture WITHOUT it both load, and the value round-trips.
///
/// Planted rather than measured on the corpus, because the two states are
/// what the property is about and a growing corpus cannot be relied on to
/// hold both. This is the one place the tolerance is falsifiable: a
/// required field, or a default that failed to apply, turns one of the two
/// arms red regardless of what the committed fixtures happen to carry.
#[test]
fn the_loader_tolerates_the_binary_client_version_key_either_way() {
    let planted = tempfile::tempdir().unwrap();
    let with_key = plant_driver_case(planted.path(), "anthropic-api", "with-binary-version");
    let without_key = plant_driver_case(planted.path(), "anthropic-api", "without-binary-version");

    let mut meta = current_meta();
    meta["case_id"] = serde_json::json!("with-binary-version");
    meta["client"]["binary_version"] = serde_json::json!("9.9.9 (Claude Code)");
    write_required_files(&with_key, &meta);

    let mut bare = current_meta();
    bare["case_id"] = serde_json::json!("without-binary-version");
    assert!(
        bare["client"]
            .as_object_mut()
            .expect("the planted client is an object")
            .remove("binary_version")
            .is_some(),
        "the planted meta must CARRY the key for its removal to be the condition under test",
    );
    write_required_files(&without_key, &bare);

    let corpus = discover_driver_fixtures(planted.path()).expect("the planted root must walk");

    assert_eq!(
        corpus.skipped, 0,
        "both states must LOAD; an additive key refuses neither",
    );
    assert_eq!(corpus.fixtures.len(), 2);

    let carried = corpus
        .fixtures
        .iter()
        .find(|f| f.meta.case_id == "with-binary-version")
        .expect("the key-carrying fixture must load");
    let absent = corpus
        .fixtures
        .iter()
        .find(|f| f.meta.case_id == "without-binary-version")
        .expect("the key-absent fixture must load");

    assert_eq!(
        carried.meta.client.binary_version, "9.9.9 (Claude Code)",
        "the value must round-trip rather than merely not refusing the key",
    );
    assert_eq!(
        absent.meta.client.binary_version, "",
        "absence must read as empty rather than backfilled from the wire value, or the \
         two versions could never disagree",
    );
    // Positive control on the arm above: the wire-side value is present on
    // BOTH, so the empty binary-side value is the key's absence and not a
    // loader that returned an all-empty `client`.
    assert_eq!(carried.meta.client.version, absent.meta.client.version);
    assert!(!absent.meta.client.version.is_empty());
}
