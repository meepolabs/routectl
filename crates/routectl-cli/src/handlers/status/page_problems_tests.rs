// The Doctor view's problem list and report against what they are written
// for: the bug form's fields, the kinds the daemon can list and the one
// outside address of the page. `include!`d into a child module of
// `page::tests`, so the script helpers there are in scope; do not add `use`
// lines here.

pub(super) const BUG_FORM: &str =
    include_str!("../../../../../.github/ISSUE_TEMPLATE/bug_report.yml");

/// The value of a `key: value` line of the form, unquoted.
fn form_value(line: &str, key: &str) -> Option<String> {
    let rest = line.trim_start().strip_prefix(key)?.strip_prefix(':')?;
    Some(rest.trim().trim_matches('"').to_string())
}

/// Every `(id, label)` of the bug form's inputs, in order: the first `label:`
/// after each `id:`.
pub(super) fn form_fields() -> Vec<(String, String)> {
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut open: Option<String> = None;
    for line in BUG_FORM.lines() {
        if let Some(id) = form_value(line, "id") {
            open = Some(id);
        } else if let Some(label) = form_value(line, "label")
            && let Some(id) = open.take()
        {
            fields.push((id, label));
        }
    }
    fields
}

/// The `[id, label]` pairs of the page's `var <name> = [ ... ]` list, one
/// pair per line.
fn labeled_pairs(name: &str) -> Vec<(String, String)> {
    let script = script();
    let needle = format!("var {name} = [");
    let start = script.find(&needle).expect("the list is declared") + needle.len();
    let end = start + script[start..].find("\n  ];").expect("the list closes");
    script[start..end]
        .lines()
        .filter_map(|line| line.trim().trim_end_matches(',').strip_prefix("['"))
        .map(|pair| {
            let pair = pair.strip_suffix("']").expect("one pair per line");
            let (id, label) = pair.split_once("', '").expect("an id and a label");
            (id.to_string(), label.to_string())
        })
        .collect()
}

/// The report fills six of the form's fields and names the others as the
/// user's; together they are the whole form, each under the form's own label.
///
/// Mutation check: spell `'step'` in REPORT_FIELDS -> red.
#[test]
fn the_report_and_the_fields_left_to_the_user_are_the_bug_form() {
    let form = form_fields();
    let filled = labeled_pairs("REPORT_FIELDS");
    let left = labeled_pairs("REPORT_FIELDS_LEFT");

    let ids: Vec<&str> = filled.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(
        ids,
        ["version", "harness", "system", "error", "steps", "actual"]
    );
    let sorted = |mut pairs: Vec<(String, String)>| {
        pairs.sort();
        pairs
    };
    assert_eq!(
        sorted(filled.into_iter().chain(left).collect()),
        sorted(form)
    );
}

/// The production Rust sources under `dir`, tests left out.
fn production_sources(dir: &std::path::Path, out: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).expect("a source folder") {
        let path = entry.expect("an entry").path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if path.is_dir() {
            production_sources(&path, out);
        } else if name.ends_with(".rs") && !name.ends_with("tests.rs") {
            out.push(std::fs::read_to_string(&path).expect("a source"));
        }
    }
}

fn leading_token(text: &str) -> String {
    text.chars()
        .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_')
        .collect()
}

/// The class a `record_translation_drop(<lane>, <class>)` call names: a
/// literal, or a constant of the same file. None for a class held in a
/// variable, which its marker names.
fn recorded_class(src: &str, args: &str) -> Option<String> {
    let class = args.split_once(',')?.1.split([',', ')']).next()?.trim();
    if let Some(literal) = class.strip_prefix('"') {
        return Some(leading_token(literal));
    }
    let value = src.split_once(&format!("const {class}: &str = \""))?.1;
    Some(leading_token(value))
}

/// Every class of lost content the sources can count: the ones their
/// `TRANSLATION-DROP` markers name and the ones a recording call names.
pub(super) fn loss_classes() -> std::collections::BTreeSet<String> {
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crates folder");
    let mut sources = Vec::new();
    for dir in ["routectl-providers/src", "routectl-cli/src/ingress"] {
        production_sources(&crates.join(dir), &mut sources);
    }
    let mut classes = std::collections::BTreeSet::new();
    for src in &sources {
        for marker in src.split("TRANSLATION-DROP: lane=").skip(1) {
            let line = marker.lines().next().unwrap_or_default();
            // Prose about the markers writes `<lane>` and `<class>`.
            if let Some((_, class)) = line.split_once(" class=") {
                classes.insert(leading_token(class));
            }
        }
        for args in src.split("record_translation_drop(").skip(1) {
            classes.extend(recorded_class(src, args));
        }
    }
    classes.remove("");
    classes
}

/// Every token of `ProblemKind` that is no known limit.
pub(super) fn problem_kinds() -> Vec<String> {
    use crate::server::problems::ProblemKind;
    use routectl_core::wire_check::{Leg, PathClass};
    let changes = [Leg::Request, Leg::Response]
        .into_iter()
        .flat_map(|leg| PathClass::ALL.map(|class| ProblemKind::UnexplainedChange { leg, class }));
    [
        ProblemKind::InternalError,
        ProblemKind::ReplyUnreadable,
        ProblemKind::ReplyNotRendered,
    ]
    .into_iter()
    .chain(changes)
    .map(ProblemKind::token)
    .collect()
}

/// The keys of the page's `var <name> = { ... }` table.
fn table_keys(name: &str) -> std::collections::BTreeSet<String> {
    literal_body(name, '{', '}')
        .lines()
        .filter_map(|line| line.trim().split_once(':'))
        .map(|(key, _)| key.trim().to_string())
        .collect()
}

/// Every class of lost content the sources can count has words on the page,
/// whichever format lost it. The classes are read from the sources, so a new
/// one fails here by its name.
///
/// Mutation check: drop `tool_choice_shape_unrepresentable` from LOSS_WORDS
/// -> red.
#[test]
fn every_class_of_lost_content_has_words() {
    let classes = loss_classes();
    let words = table_keys("LOSS_WORDS");

    for (how, class) in [
        ("a marker", "tool_choice_shape_unrepresentable"),
        ("a literal in a call", "output_item_unrepresentable"),
        ("a constant in a call", "namespace_tool_name_collision"),
    ] {
        assert!(classes.contains(class), "positive control: {how}: {class}");
    }
    let wordless: Vec<&String> = classes.difference(&words).collect();
    assert_eq!(wordless, Vec::<&String>::new());
}

/// The http(s) addresses in the code of `src`.
fn web_addresses(src: &str) -> Vec<String> {
    let code = strip_js_comments(src);
    let mut found: Vec<String> = ["http://", "https://"]
        .into_iter()
        .flat_map(|scheme| code.match_indices(scheme))
        .map(|(at, _)| {
            let rest = &code[at..];
            rest[..rest.find(['\'', '"', '`']).unwrap_or(rest.len())].to_string()
        })
        .collect();
    found.sort();
    found
}

/// The page's own script names one outside address, the bug form's. Beside it
/// stand the SVG namespace, which is a name and never fetched, and the scheme
/// Now puts before the daemon's own address.
///
/// Mutation check: add a second address literal to the report part -> red.
#[test]
fn the_script_names_one_outside_address() {
    let form = "https://github.com/meepolabs/routectl/issues/new";
    let own: String = super::view_contract::NAMED_PARTS
        .iter()
        .filter(|(name, _)| *name != "dash_05_idiomorph.js")
        .map(|(_, src)| *src)
        .collect();
    // The favicons spell the namespace once per state, inside a data: URI.
    let mut named = web_addresses(&own);
    named.dedup();

    assert_eq!(named, ["http://", "http://www.w3.org/2000/svg", form]);
    assert!(script().contains(&format!("var REPORT_FORM_URL = '{form}';")));
    assert_eq!(web_addresses("x('https://b.c/d');"), ["https://b.c/d"]);
}

/// The report is a dialog outside the views the refresh rewrites, its link
/// opens a new tab that learns nothing of this page, and it carries no
/// address until the script gives it one.
///
/// Mutation check: move the dialog into `pane-doctor`, or drop `noreferrer`
/// -> red.
#[test]
fn the_report_dialog_sits_outside_the_views_with_a_closed_link() {
    let markup = strip_html_comments(MARKUP);
    let main_end = markup.find("</main>").expect("the views close");
    let dialog = markup.find("<dialog ").expect("a dialog");
    let link = &markup[markup.find("id=\"report-go\"").expect("the link")..];
    let tag = &link[..link.find('>').expect("the tag closes")];

    assert!(dialog > main_end);
    assert!(tag.contains("target=\"_blank\""), "{tag}");
    assert!(tag.contains("rel=\"noopener noreferrer\""), "{tag}");
    assert!(!tag.contains("href"), "{tag}");
}
