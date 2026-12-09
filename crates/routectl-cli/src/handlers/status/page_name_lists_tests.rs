// The page's hand-kept lists of which names are config names (set in
// monospace) and which are words, welded to the Rust code that writes those
// names: the attention kinds to `AttentionKind`, the doctor lists to the
// doctor's finding producers and to a whole report built from the dense
// review case. `include!`d into a child module of `page::tests`, so
// `string_array` is in scope.

use std::collections::BTreeSet;

use crate::commands::config_effective::tuning_kind;
use crate::commands::doctor::attention::AttentionKind;
use crate::handlers::status::panel_fixtures::FIXTURE_NOW_MS;
use crate::handlers::status::ui_case_fixtures::{CaseSource, UiCase};
use routectl_router::TuningTargetKind;

/// The attention kinds whose subject is words or a doctor check's name, not
/// a config name.
const ATTN_WORD_KINDS: &[&str] = &["driver_stopped", "records_dropped", "doctor_failure"];

/// The sources that build doctor findings, by path under `src/` for the
/// failure message: every file of the doctor and probe commands that writes
/// a `Finding {` literal (pinned by
/// every_finding_producer_is_scanned).
const DOCTOR_PRODUCERS: &[(&str, &str)] = &[
    (
        "commands/doctor/sections.rs",
        include_str!("../../commands/doctor/sections.rs"),
    ),
    (
        "commands/doctor/cache_section.rs",
        include_str!("../../commands/doctor/cache_section.rs"),
    ),
    (
        "commands/doctor/served.rs",
        include_str!("../../commands/doctor/served.rs"),
    ),
    (
        "commands/probe/mod.rs",
        include_str!("../../commands/probe/mod.rs"),
    ),
];

fn js_set(name: &str) -> BTreeSet<String> {
    string_array(name).into_iter().collect()
}

/// Every attention kind is either one whose subject the page sets as a
/// config name or one pinned here as words, never both: a kind added to
/// `AttentionKind` fails this until it is placed in one of the two.
///
/// Mutation checks: drop `usage_poll_failing` from ATTN_NAMED_KINDS -> red;
/// misspell `pool_empty` there -> red.
#[test]
fn the_named_attention_kinds_split_the_attention_kinds_with_the_word_kinds() {
    let named = js_set("ATTN_NAMED_KINDS");
    let words: BTreeSet<String> = ATTN_WORD_KINDS.iter().map(|k| (*k).to_string()).collect();
    let kinds: BTreeSet<String> = AttentionKind::ALL
        .iter()
        .map(|k| k.as_str().to_string())
        .collect();

    assert!(named.is_disjoint(&words), "{named:?} vs {words:?}");
    assert_eq!(
        named.union(&words).cloned().collect::<BTreeSet<_>>(),
        kinds,
        "ATTN_NAMED_KINDS plus the word kinds are not the attention kinds"
    );
}

/// A string constant `const NAME: &str = "value"` declared in any producer.
fn producer_const(ident: &str) -> Option<String> {
    let needle = format!("const {ident}: &str = \"");
    DOCTOR_PRODUCERS.iter().find_map(|(_, src)| {
        let at = src.find(&needle)? + needle.len();
        Some(src[at..at + src[at..].find('"')?].to_string())
    })
}

/// How a producer writes a finding's name.
#[derive(Debug)]
enum NameForm {
    /// A fixed string: `name: "learning".to_string()`.
    Literal(String),
    /// A format whose text before its first argument is this: `name:
    /// format!("parked seat {}", ..)`. Empty when it starts with an argument.
    Prefix(String),
    /// Anything else: a value from the config or the report.
    Computed,
}

fn name_form(expr: &str) -> NameForm {
    if let Some(rest) = expr.strip_prefix('"') {
        return NameForm::Literal(rest[..rest.find('"').expect("a closed name")].to_string());
    }
    if let Some(rest) = expr.strip_prefix("format!(\"") {
        return NameForm::Prefix(rest[..rest.find(['{', '"']).expect("a format")].to_string());
    }
    NameForm::Computed
}

/// The `Finding {` struct literals in `src`'s code above its inline test
/// module: every occurrence but a return type (`-> Finding {`).
fn finding_literals(src: &str) -> usize {
    let code = crate::handlers::status::production_source::production_source(src);
    code.lines()
        .map(|line| line.matches("Finding {").count() - line.matches("-> Finding {").count())
        .sum()
}

/// Every finding literal in the producers: a line that is only `section:
/// <s>,` followed by a `name: <expr>` line, the section resolved to its
/// token. Panics when a producer holds a finding literal the scan cannot
/// read in that shape, so no finding drops out of the checks unseen.
fn producer_findings() -> Vec<(&'static str, String, NameForm)> {
    let mut out = Vec::new();
    for (path, src) in DOCTOR_PRODUCERS {
        let before = out.len();
        let code = crate::handlers::status::production_source::production_source(src);
        let lines: Vec<&str> = code.lines().map(str::trim).collect();
        for pair in lines.windows(2) {
            let (Some(token), Some(expr)) = (
                pair[0]
                    .strip_prefix("section: ")
                    .and_then(|t| t.strip_suffix(',')),
                pair[1].strip_prefix("name: "),
            ) else {
                continue;
            };
            let section = token.strip_prefix('"').map_or_else(
                || producer_const(token).unwrap_or_else(|| panic!("{path}: section {token}")),
                |quoted| quoted.trim_end_matches('"').to_string(),
            );
            out.push((*path, section, name_form(expr)));
        }
        assert_eq!(
            out.len() - before,
            finding_literals(src),
            "{path}: a finding literal the scan cannot read as `section:` then `name:`"
        );
    }
    out
}

/// The files under `dir` (relative to `src/`) whose code, test files
/// aside, writes a finding literal.
fn finding_files(dir: &str) -> BTreeSet<String> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let entries = std::fs::read_dir(root.join(dir)).unwrap_or_else(|e| panic!("{dir}: {e}"));
    entries
        .map(|entry| entry.expect("a directory entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        .filter(|path| !path.to_string_lossy().ends_with("_tests.rs"))
        .filter(|path| {
            let src = std::fs::read_to_string(path).expect("a readable source");
            finding_literals(&src) > 0
        })
        .map(|path| {
            let name = path.file_name().expect("a file name").to_string_lossy();
            format!("{dir}/{name}")
        })
        .collect()
}

/// DOCTOR_PRODUCERS is exactly the doctor and probe files that write a
/// finding literal, so a new producer is scanned from the change that adds
/// it.
///
/// Mutation checks: drop `commands/doctor/served.rs` from DOCTOR_PRODUCERS
/// -> red; list `commands/doctor/mod.rs` again -> red.
#[test]
fn every_finding_producer_is_scanned() {
    let walked: BTreeSet<String> = ["commands/doctor", "commands/probe"]
        .into_iter()
        .flat_map(finding_files)
        .collect();
    let listed: BTreeSet<String> = DOCTOR_PRODUCERS
        .iter()
        .map(|(path, _)| (*path).to_string())
        .collect();

    assert!(
        walked.contains("commands/doctor/sections.rs"),
        "premise, the walk finds the producers: {walked:?}"
    );
    assert_eq!(listed, walked);
}

/// The script's name for the prices section's tables check is the name
/// price_tables_finding writes, so the check is never counted as a model.
///
/// Mutation check: spell PRICES_TABLES_CHECK `'price table'` -> red.
#[test]
fn the_prices_tables_check_is_the_name_the_doctor_writes() {
    let script = script();
    let needle = "var PRICES_TABLES_CHECK = '";
    let start = script
        .find(needle)
        .expect("dashboard JS declares PRICES_TABLES_CHECK")
        + needle.len();
    let end = start + script[start..].find('\'').expect("the literal closes");
    let tables = crate::commands::doctor::price_tables_finding(Default::default());

    assert_eq!(&script[start..end], tables.name);
}

/// In a section whose checks the page sets as config names, a name the
/// producer writes as fixed text is in DOC_WORD_NAMES, and a format that
/// starts with text starts with a DOC_NAME_LEADS entry; so a check named in
/// words is never set in monospace. Positive control: the scan reads the
/// fixed names, prefixes and the section constants of every producer.
///
/// Mutation checks: drop `reload` from DOC_WORD_NAMES -> red; drop
/// `parked seat ` from DOC_NAME_LEADS -> red; write `name:` before
/// `section:` in unusable_seat_finding -> red (a finding the scan cannot
/// read).
#[test]
fn a_doctor_check_named_in_words_is_listed_as_words() {
    let named = js_set("DOC_NAMED_SECTIONS");
    let words = js_set("DOC_WORD_NAMES");
    let leads = js_set("DOC_NAME_LEADS");
    let found = producer_findings();

    let mut misses = Vec::new();
    for (path, section, form) in &found {
        if !named.contains(section) {
            continue;
        }
        match form {
            NameForm::Literal(text) if !words.contains(text) => {
                misses.push(format!("{path}: {section} `{text}`"));
            }
            NameForm::Prefix(text) if !text.is_empty() && !leads.contains(text) => {
                misses.push(format!("{path}: {section} `{text}...`"));
            }
            _ => {}
        }
    }
    assert!(misses.is_empty(), "named in words, not listed: {misses:?}");

    let sections: BTreeSet<&str> = found.iter().map(|(_, s, _)| s.as_str()).collect();
    for section in ["cache", "pools", "auth", "probe"] {
        assert!(
            sections.contains(section),
            "premise, the scan read `{section}`"
        );
    }
    let literal = |want: &str| {
        found
            .iter()
            .any(|(_, _, f)| matches!(f, NameForm::Literal(t) if t == want))
    };
    assert!(
        literal("validation") && literal("cache markers"),
        "premise, the scan reads fixed names"
    );
    assert!(
        found
            .iter()
            .any(|(_, _, f)| matches!(f, NameForm::Prefix(t) if t == "parked seat ")),
        "premise, the scan reads format prefixes"
    );
}

/// Each DOC_NAMED_SECTIONS entry is a section the doctor writes, each
/// DOC_WORD_NAMES entry is a name some producer writes as text, and each
/// DOC_NAME_LEADS entry is a producer's format prefix or a tuning kind and
/// its space: an entry whose producer is gone fails here.
///
/// Mutation check: add `stale words` to DOC_WORD_NAMES -> red.
#[test]
fn every_doctor_name_list_entry_has_a_producer() {
    let sources: String = DOCTOR_PRODUCERS.iter().map(|(_, src)| *src).collect();
    let sections: BTreeSet<String> = producer_findings()
        .into_iter()
        .map(|(_, section, _)| section)
        .collect();
    let tuning: BTreeSet<String> = [TuningTargetKind::Provider, TuningTargetKind::Model]
        .into_iter()
        .map(|kind| format!("{} ", tuning_kind(kind)))
        .collect();

    for section in js_set("DOC_NAMED_SECTIONS") {
        assert!(
            sections.contains(&section),
            "no producer writes `{section}`"
        );
    }
    for word in js_set("DOC_WORD_NAMES") {
        assert!(
            sources.contains(&format!("\"{word}\"")),
            "no producer writes `{word}`"
        );
    }
    for lead in js_set("DOC_NAME_LEADS") {
        assert!(
            tuning.contains(&lead) || sources.contains(&format!("format!(\"{lead}")),
            "no producer writes `{lead}...`"
        );
    }
}

/// In a whole report (the dense review case's), every check name in a
/// section the page sets as config names is a word name, a lead and a name,
/// or one config name with no space in it: a name with a space that is
/// neither would be set in monospace as if it were one name. Positive
/// control: the report has all three kinds of name.
///
/// Mutation check: drop `lane ` from DOC_NAME_LEADS -> red.
#[test]
fn a_whole_report_names_its_checks_as_the_page_lists_them() {
    let named = js_set("DOC_NAMED_SECTIONS");
    let words = js_set("DOC_WORD_NAMES");
    let leads = js_set("DOC_NAME_LEADS");
    let aggregate =
        CaseSource::open(UiCase::Dense, FIXTURE_NOW_MS, "127.0.0.1:8787").aggregate(FIXTURE_NOW_MS);
    let findings = aggregate["panels"]["doctor"]["data"]["report"]["findings"]
        .as_array()
        .expect("the dense report's findings");

    let (mut worded, mut led, mut bare) = (0, 0, 0);
    let mut misses = Vec::new();
    for finding in findings {
        let section = finding["section"].as_str().expect("a section");
        let name = finding["name"].as_str().expect("a name");
        if !named.contains(section) {
            continue;
        }
        if words.contains(name) {
            worded += 1;
        } else if leads.iter().any(|lead| name.starts_with(lead.as_str())) {
            led += 1;
        } else if name.contains(' ') {
            misses.push(format!("{section}: `{name}`"));
        } else {
            bare += 1;
        }
    }
    assert!(misses.is_empty(), "named in words, not listed: {misses:?}");
    assert!(
        worded > 0 && led > 0 && bare > 0,
        "premise, word, lead and bare names: {worded} {led} {bare}"
    );
}
