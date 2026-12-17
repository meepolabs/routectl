//! Every `doc_link!` call names a real heading, and no other production
//! string points a reader at a docs page.
//!
//! The production side comes from the shared source walk
//! ([`crate::source_walk_tests`]). Inside a kept file, every node whose
//! `cfg` cannot hold without `test` is pruned, doc comments and `#[ignore]`
//! text are skipped, and macro bodies are read as tokens, so a call or a
//! literal inside `concat!` or a `tracing` macro counts. An item-position
//! `include!` is followed into the included file, as the refusal census
//! does; one in any other position is an error. A `use` that renames the
//! macro, and a `pub use` of it outside the defining crate's root, are
//! refused, so every call is spelled `doc_link!` and the scan sees it.
//!
//! A call's anchor must equal GitHub's anchor for exactly one ATX heading
//! outside fenced code in `docs/<file>`. [`Slugger`] is GitHub's rule
//! (github-slugger) restricted to ASCII, and a linked heading must be ASCII.

use std::collections::BTreeMap;
use std::path::Path;

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::visit::Visit;
use syn::{Attribute, Expr, ImplItem, Item, Meta, Token, TraitItem};

use crate::source_walk_tests::{
    expr_attrs, impl_item_attrs, is_test_only, item_attrs, production_files, trait_item_attrs,
    workspace_crates_dir,
};

const MACRO_NAME: &str = "doc_link";

/// The one production file allowed to spell the blob URL.
const DEFINING_FILE: &str = "routectl-core/src/doc_link.rs";

/// The production files allowed to re-export the macro under its own name.
const REEXPORTING_FILES: &[&str] = &[DEFINING_FILE, "routectl-core/src/lib.rs"];

const BLOB_URL: &str = concat!("github.com/meepolabs/", "routectl/blob/");

/// The include macro's name as written in source, split so this file carries
/// no literal call site for the fragment formatter's scan to parse.
const INCLUDE_MACRO: &str = concat!("inc", "lude!");

/// Macros whose literal argument names a file to read at compile time, not
/// text anyone reads.
const FILE_READING_MACROS: &[&str] = &["include_str", "include_bytes"];

/// Attributes whose text is never printed.
const SILENT_ATTRIBUTES: &[&str] = &["doc", "ignore", "path", "cfg", "cfg_attr"];

/// GitHub's heading anchor rule (github-slugger) for ASCII text: lowercase,
/// keep letters, digits, `-`, `_` and spaces, drop the rest, turn each space
/// into `-`; a repeat of an earlier anchor gets `-1`, `-2`, ... and never
/// collides with one already given out.
#[derive(Default)]
struct Slugger {
    occurrences: BTreeMap<String, u32>,
}

impl Slugger {
    fn slug(&mut self, text: &str) -> String {
        let original: String = text
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ' '))
            .map(|c| if c == ' ' { '-' } else { c })
            .collect();
        let mut result = original.clone();
        while self.occurrences.contains_key(&result) {
            let count = self
                .occurrences
                .get_mut(&original)
                .expect("the original slug was recorded before any repeat");
            *count += 1;
            result = format!("{original}-{count}");
        }
        self.occurrences.insert(result.clone(), 0);
        result
    }
}

/// The text of every ATX heading outside fenced code, in source order.
fn headings(markdown: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    for line in markdown.lines() {
        let trimmed = line.trim_start();
        let run = |ch: char| trimmed.chars().take_while(|&c| c == ch).count();
        if let Some((ch, len)) = fence {
            if run(ch) >= len && trimmed.trim_start_matches(ch).trim().is_empty() {
                fence = None;
            }
            continue;
        }
        if let Some(ch) = ['`', '~'].into_iter().find(|&ch| run(ch) >= 3) {
            fence = Some((ch, run(ch)));
            continue;
        }
        if let Some(text) = atx_heading_text(line) {
            found.push(text);
        }
    }
    found
}

/// The text of `line` when it is an ATX heading: up to three spaces, one to
/// six `#`, then a space or the end; a closing run of `#` is dropped.
fn atx_heading_text(line: &str) -> Option<String> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let level = rest.chars().take_while(|&c| c == '#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let body = &rest[level..];
    if !(body.is_empty() || body.starts_with([' ', '\t'])) {
        return None;
    }
    let body = body.trim();
    let without_closing = body.trim_end_matches('#');
    let text = if without_closing.is_empty() || without_closing.ends_with([' ', '\t']) {
        without_closing.trim_end()
    } else {
        body
    };
    Some(text.to_string())
}

/// Every heading of `markdown` with its anchor, in source order.
fn anchored_headings(markdown: &str) -> Vec<(String, String)> {
    let mut slugger = Slugger::default();
    headings(markdown)
        .into_iter()
        .map(|text| {
            let anchor = slugger.slug(&text);
            (text, anchor)
        })
        .collect()
}

/// One `doc_link!` call: the file it is in and its arguments, or why they
/// are not two string literals.
#[derive(Clone, Debug)]
struct Call {
    in_file: String,
    args: Result<(String, String), String>,
}

/// What the scan of a tree found.
struct Scan {
    files: usize,
    calls: Vec<Call>,
    problems: Vec<String>,
}

/// Scan every production source under `crates_dir` against the pages in
/// `docs_dir`. An unclassifiable source shape is an error, never a skip.
fn scan_tree(crates_dir: &Path, docs_dir: &Path) -> Result<Scan, String> {
    let files = production_files(crates_dir)?;
    let mut calls = Vec::new();
    let mut problems = Vec::new();
    for file in &files {
        let mut scan = LinkScan::new(&file.relative, &file.dir);
        scan.visit_file(&file.parsed);
        scan.result?;
        problems.extend(literal_problems(&file.relative, &scan.literals));
        problems.extend(scan.import_problems);
        calls.extend(scan.calls);
    }
    for call in &calls {
        problems.extend(call_problem(call, docs_dir));
    }
    problems.extend(version_problems(crates_dir, &calls));
    Ok(Scan {
        files: files.len(),
        calls,
        problems,
    })
}

/// Whether `literal` holds a path-like token ending in `.md`, as
/// `docs/LOGGING.md` or a bare `CLAUDE.md` does.
fn names_a_markdown_file(literal: &str) -> bool {
    let is_path_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/');
    literal
        .split(|c: char| !is_path_char(c))
        .map(|token| token.trim_end_matches('.'))
        .any(|token| {
            token.len() > ".md".len()
                && token.to_ascii_lowercase().ends_with(".md")
                && token[..token.len() - ".md".len()]
                    .chars()
                    .last()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        })
}

fn literal_problems(file: &str, literals: &[String]) -> Vec<String> {
    let mut problems = Vec::new();
    for literal in literals {
        if names_a_markdown_file(literal) {
            problems.push(format!(
                "{file}: the literal {literal:?} names a .md file; link the page with \
                 {MACRO_NAME}! instead"
            ));
        }
        if file != DEFINING_FILE && literal.contains(BLOB_URL) {
            problems.push(format!(
                "{file}: the literal {literal:?} builds a docs URL by hand; use {MACRO_NAME}! \
                 instead"
            ));
        }
    }
    problems
}

/// Why `call` does not name exactly one ASCII heading of a page in
/// `docs_dir`, if it does not.
fn call_problem(call: &Call, docs_dir: &Path) -> Option<String> {
    let in_file = &call.in_file;
    let (page, anchor) = match &call.args {
        Ok(args) => args,
        Err(err) => return Some(format!("{in_file}: {err}")),
    };
    let link = format!("{page}#{anchor}");
    let is_markdown = Path::new(page).extension().is_some_and(|ext| ext == "md");
    if page.contains(['/', '\\']) || !is_markdown {
        return Some(format!(
            "{in_file}: {link}: the file must be a page name directly under docs/"
        ));
    }
    let markdown = match std::fs::read_to_string(docs_dir.join(page)) {
        Ok(markdown) => markdown,
        Err(err) => return Some(format!("{in_file}: {link}: cannot read docs/{page}: {err}")),
    };
    let matching: Vec<String> = anchored_headings(&markdown)
        .into_iter()
        .filter(|(_, slug)| slug == anchor)
        .map(|(text, _)| text)
        .collect();
    match matching.as_slice() {
        [] => Some(format!(
            "{in_file}: {link}: no heading in docs/{page} has this anchor"
        )),
        [text] if !text.is_ascii() => Some(format!(
            "{in_file}: {link}: the linked heading {text:?} is not ASCII"
        )),
        [text] if text.contains("](") || text.contains('<') => Some(format!(
            "{in_file}: {link}: the linked heading {text:?} carries link or HTML markup the \
             anchor rule here does not model"
        )),
        [_] => None,
        _ => Some(format!(
            "{in_file}: {link}: more than one heading in docs/{page} has this anchor"
        )),
    }
}

/// A crate with a call must print the workspace version, the one the
/// release tag carries.
fn version_problems(crates_dir: &Path, calls: &[Call]) -> Vec<String> {
    let mut crates: Vec<&str> = calls
        .iter()
        .filter_map(|call| call.in_file.split('/').next())
        .collect();
    crates.sort_unstable();
    crates.dedup();
    let mut problems = Vec::new();
    for name in crates {
        let manifest = crates_dir.join(name).join("Cargo.toml");
        let inherits = std::fs::read_to_string(&manifest).is_ok_and(|text| {
            package_section(&text)
                .lines()
                .any(|line| line.trim() == "version.workspace = true")
        });
        if !inherits {
            problems.push(format!(
                "{name}: calls {MACRO_NAME}! but its Cargo.toml [package] does not set \
                 `version.workspace = true`"
            ));
        }
    }
    problems
}

fn package_section(manifest: &str) -> &str {
    let Some(start) = manifest.find("[package]") else {
        return "";
    };
    let body = &manifest[start + "[package]".len()..];
    body.find("\n[").map_or(body, |end| &body[..end])
}

/// Parse a call's argument tokens: exactly two string literals.
fn call_args(tokens: TokenStream) -> Result<(String, String), String> {
    let refused = || {
        format!("{MACRO_NAME}!({tokens}) must take two string literals, the page and the anchor")
    };
    let args = Punctuated::<Expr, Token![,]>::parse_terminated
        .parse2(tokens.clone())
        .map_err(|_| refused())?;
    let literals: Vec<String> = args
        .iter()
        .filter_map(|arg| match arg {
            Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(text),
                ..
            }) => Some(text.value()),
            _ => None,
        })
        .collect();
    match <[String; 2]>::try_from(literals) {
        Ok(pair) if args.len() == 2 => Ok(pair.into()),
        _ => Err(refused()),
    }
}

/// Collects the calls and the string literals in the parts of one file a
/// non-test build compiles. The first shape it cannot classify is kept in
/// `result`; the caller reads it.
struct LinkScan<'f> {
    file: &'f str,
    dir: &'f Path,
    calls: Vec<Call>,
    literals: Vec<String>,
    import_problems: Vec<String>,
    result: Result<(), String>,
}

impl<'f> LinkScan<'f> {
    const fn new(file: &'f str, dir: &'f Path) -> Self {
        Self {
            file,
            dir,
            calls: Vec::new(),
            literals: Vec::new(),
            import_problems: Vec::new(),
            result: Ok(()),
        }
    }

    fn fail(&mut self, err: String) {
        if self.result.is_ok() {
            self.result = Err(err);
        }
    }

    fn keeps(&mut self, attrs: &[Attribute]) -> bool {
        match is_test_only(self.file, attrs) {
            Ok(test_only) => !test_only,
            Err(err) => {
                self.fail(err);
                false
            }
        }
    }

    fn record_call(&mut self, tokens: TokenStream) {
        self.calls.push(Call {
            in_file: self.file.to_string(),
            args: call_args(tokens),
        });
    }

    /// Refuse every leaf of `tree` that renames the macro, and every leaf
    /// that re-exports it from a file not allowed to.
    fn check_use_tree(&mut self, tree: &syn::UseTree, is_pub: bool) {
        match tree {
            syn::UseTree::Path(path) => self.check_use_tree(&path.tree, is_pub),
            syn::UseTree::Group(group) => {
                for item in &group.items {
                    self.check_use_tree(item, is_pub);
                }
            }
            syn::UseTree::Rename(rename) if rename.ident == MACRO_NAME => {
                self.import_problems.push(format!(
                    "{}: `use .. {MACRO_NAME} as {}` renames the macro; call {MACRO_NAME}! by \
                     name so this check sees every link",
                    self.file, rename.rename
                ));
            }
            syn::UseTree::Name(name)
                if is_pub
                    && name.ident == MACRO_NAME
                    && !REEXPORTING_FILES.contains(&self.file) =>
            {
                self.import_problems.push(format!(
                    "{}: `pub use .. {MACRO_NAME}` re-exports the macro; call \
                     routectl_core::{MACRO_NAME}! by name instead",
                    self.file
                ));
            }
            _ => {}
        }
    }

    fn visit_included(&mut self, mac: &syn::Macro) {
        let parsed = mac
            .parse_body::<syn::LitStr>()
            .map_err(|err| {
                format!(
                    "{} carries an `{INCLUDE_MACRO}` whose argument is not one string literal \
                     ({err})",
                    self.file
                )
            })
            .and_then(|path| {
                let included = self.dir.join(path.value());
                std::fs::read_to_string(&included)
                    .map_err(|err| format!("cannot read {}: {err}", included.display()))
                    .and_then(|source| {
                        syn::parse_file(&source)
                            .map_err(|err| format!("cannot parse {}: {err}", included.display()))
                    })
            });
        match parsed {
            Ok(file) => {
                for item in &file.items {
                    self.visit_item(item);
                }
            }
            Err(err) => self.fail(err),
        }
    }

    fn scan_tokens(&mut self, tokens: TokenStream) {
        let trees: Vec<TokenTree> = tokens.into_iter().collect();
        let mut at = 0;
        while at < trees.len() {
            at += match &trees[at..] {
                [TokenTree::Punct(hash), TokenTree::Group(attr), ..]
                    if hash.as_char() == '#' && is_silent_attribute_group(attr) =>
                {
                    2
                }
                [
                    TokenTree::Punct(hash),
                    TokenTree::Punct(bang),
                    TokenTree::Group(attr),
                    ..,
                ] if hash.as_char() == '#'
                    && bang.as_char() == '!'
                    && is_silent_attribute_group(attr) =>
                {
                    3
                }
                [
                    TokenTree::Ident(name),
                    TokenTree::Punct(bang),
                    TokenTree::Group(args),
                    ..,
                ] if bang.as_char() == '!' && name == MACRO_NAME => {
                    self.record_call(args.stream());
                    3
                }
                [
                    TokenTree::Ident(name),
                    TokenTree::Punct(bang),
                    TokenTree::Group(_),
                    ..,
                ] if bang.as_char() == '!'
                    && FILE_READING_MACROS.iter().any(|reader| name == reader) =>
                {
                    3
                }
                [TokenTree::Group(group), ..] => {
                    self.scan_tokens(group.stream());
                    1
                }
                [TokenTree::Literal(literal), ..] => {
                    if let syn::Lit::Str(text) = syn::Lit::new(literal.clone()) {
                        self.literals.push(text.value());
                    }
                    1
                }
                _ => 1,
            };
        }
    }
}

/// Whether the bracket group after a `#` is a doc comment or another
/// attribute whose text is never printed.
fn is_silent_attribute_group(group: &proc_macro2::Group) -> bool {
    group.delimiter() == Delimiter::Bracket
        && matches!(
            group.stream().into_iter().next(),
            Some(TokenTree::Ident(name)) if SILENT_ATTRIBUTES.iter().any(|silent| name == silent)
        )
}

fn macro_name(mac: &syn::Macro) -> Option<String> {
    mac.path
        .segments
        .last()
        .map(|segment| segment.ident.to_string())
}

impl<'ast> Visit<'ast> for LinkScan<'_> {
    fn visit_attribute(&mut self, attr: &'ast Attribute) {
        if SILENT_ATTRIBUTES
            .iter()
            .any(|silent| attr.path().is_ident(silent))
        {
            return;
        }
        match &attr.meta {
            Meta::Path(_) => {}
            Meta::List(list) => self.scan_tokens(list.tokens.clone()),
            Meta::NameValue(pair) => self.visit_expr(&pair.value),
        }
    }

    fn visit_item(&mut self, item: &'ast Item) {
        if !self.keeps(item_attrs(item)) {
            return;
        }
        if let Item::Macro(mac) = item
            && mac.mac.path.is_ident("include")
        {
            self.visit_included(&mac.mac);
            return;
        }
        syn::visit::visit_item(self, item);
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        let is_pub = !matches!(item.vis, syn::Visibility::Inherited);
        self.check_use_tree(&item.tree, is_pub);
    }

    fn visit_impl_item(&mut self, item: &'ast ImplItem) {
        if self.keeps(impl_item_attrs(item)) {
            syn::visit::visit_impl_item(self, item);
        }
    }

    fn visit_trait_item(&mut self, item: &'ast TraitItem) {
        if self.keeps(trait_item_attrs(item)) {
            syn::visit::visit_trait_item(self, item);
        }
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        if self.keeps(expr_attrs(expr)) {
            syn::visit::visit_expr(self, expr);
        }
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if self.keeps(&local.attrs) {
            syn::visit::visit_local(self, local);
        }
    }

    fn visit_stmt_macro(&mut self, stmt: &'ast syn::StmtMacro) {
        if self.keeps(&stmt.attrs) {
            syn::visit::visit_stmt_macro(self, stmt);
        }
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        if self.keeps(&arm.attrs) {
            syn::visit::visit_arm(self, arm);
        }
    }

    fn visit_field_value(&mut self, field: &'ast syn::FieldValue) {
        if self.keeps(&field.attrs) {
            syn::visit::visit_field_value(self, field);
        }
    }

    fn visit_field(&mut self, field: &'ast syn::Field) {
        if self.keeps(&field.attrs) {
            syn::visit::visit_field(self, field);
        }
    }

    fn visit_variant(&mut self, variant: &'ast syn::Variant) {
        if self.keeps(&variant.attrs) {
            syn::visit::visit_variant(self, variant);
        }
    }

    fn visit_lit_str(&mut self, text: &'ast syn::LitStr) {
        self.literals.push(text.value());
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        let name = macro_name(mac).unwrap_or_default();
        if name == "include" {
            self.fail(format!(
                "{} carries an `{INCLUDE_MACRO}` outside item position; this scan does not read \
                 it",
                self.file
            ));
        } else if name == MACRO_NAME {
            self.record_call(mac.tokens.clone());
        } else if !FILE_READING_MACROS.contains(&name.as_str()) {
            self.scan_tokens(mac.tokens.clone());
        }
    }
}

/// The repository root: the parent of `crates/`.
fn repo_root() -> std::path::PathBuf {
    workspace_crates_dir()
        .parent()
        .expect("the crates directory has a parent")
        .to_path_buf()
}

#[test]
fn the_macro_expands_to_the_page_at_this_release_tag() {
    let link = crate::doc_link!("CONFIGURATION.md", "x");

    assert_eq!(
        link,
        format!(
            "https://github.com/meepolabs/routectl/blob/v{}/docs/CONFIGURATION.md#x",
            env!("CARGO_PKG_VERSION")
        )
    );
}

#[test]
fn every_doc_link_names_one_heading_and_no_message_spells_a_docs_path() {
    // Arrange
    let root = repo_root();

    // Act
    let scan =
        scan_tree(&workspace_crates_dir(), &root.join("docs")).expect("the production scan runs");

    // Assert: the walk reached the real tree and found the linked sites.
    assert!(
        scan.files > 300,
        "the walk found only {} production sources; wrong directory?",
        scan.files
    );
    assert!(
        scan.calls.len() >= 4,
        "only {} {MACRO_NAME}! calls found: {:?}",
        scan.calls.len(),
        scan.calls
    );
    let found: Vec<(String, String, String)> = scan
        .calls
        .iter()
        .filter_map(|call| {
            let (page, anchor) = call.args.as_ref().ok()?;
            Some((call.in_file.clone(), page.clone(), anchor.clone()))
        })
        .collect();
    for (in_file, page, anchor) in [
        (
            "routectl-router/src/config/validate.rs",
            "CONFIGURATION.md",
            "config-schema-version-version",
        ),
        (
            "routectl-router/src/factory/validate.rs",
            "CONFIGURATION.md",
            "same-target-retry-counts-retryclasses",
        ),
        (
            "routectl-router/src/factory/warnings.rs",
            "PROVIDER-QUIRKS.md",
            "deepseek-anthropic-and-similar-context_management-beta-emulation",
        ),
        (
            "routectl-cli/src/main.rs",
            "CONFIGURATION.md",
            "model-prices-modelsxpricing",
        ),
    ] {
        let wanted = (in_file.to_string(), page.to_string(), anchor.to_string());
        assert!(
            found.contains(&wanted),
            "missing call {wanted:?} in {found:?}"
        );
    }
    assert_eq!(scan.problems, Vec::<String>::new());
}

/// github-slugger's own fixtures, every row whose input is ASCII, in file
/// order through one slugger (repeats are stateful), from
/// <https://github.com/Flet/github-slugger> `test/fixtures.json` at commit
/// 3461c4350868329c8530904d170358bca1d31448 (ISC licence).
const UPSTREAM_ASCII_ROWS: &[(&str, &str, &str)] = &[
    ("Basic usage", "alpha", "alpha"),
    ("Basic usage (again)", "alpha", "alpha-1"),
    ("Camelcase", "bravoCharlieDelta", "bravocharliedelta"),
    ("Prototypal injection: proto", "__proto__", "__proto__"),
    (
        "Prototypal injection: proto (again)",
        "__proto__",
        "__proto__-1",
    ),
    (
        "Prototypal injection: has own",
        "hasOwnProperty",
        "hasownproperty",
    ),
    ("Repetition (1)", "echo", "echo"),
    ("Repetition (2)", "echo", "echo-1"),
    ("Repetition (3)", "echo 1", "echo-1-1"),
    ("Repetition (4)", "echo-1", "echo-1-2"),
    ("Repetition (5)", "echo", "echo-2"),
    ("More repetition (1)", "foxtrot-1", "foxtrot-1"),
    ("More repetition (2)", "foxtrot", "foxtrot"),
    ("More repetition (3)", "foxtrot", "foxtrot-2"),
    (
        "Characters: dash",
        "heading with a - dash",
        "heading-with-a---dash",
    ),
    (
        "Characters: underscore",
        "heading with an _ underscore",
        "heading-with-an-_-underscore",
    ),
    (
        "Characters: dot",
        "heading with a period.txt",
        "heading-with-a-periodtxt",
    ),
    (
        "Characters: dots, parents, brackets",
        "exchange.bind_headers(exchange, routing [, bindCallback])",
        "exchangebind_headersexchange-routing--bindcallback",
    ),
    ("Characters: space", " ", "-"),
    ("Characters: initial space", " a", "-a"),
    ("Characters: final space", "a ", "a-"),
    ("Characters: initial and final spaces", " a ", "-a-"),
    ("Characters: initial and final dashes", "-a-", "-a--1"),
    ("Some more duplicates (1)", "golf", "golf"),
    ("Some more duplicates (2)", "golf", "golf-1"),
    ("Some more duplicates (3)", "golf", "golf-2"),
    ("Non-ascii: -", "dash-dash", "dash-dash"),
    (
        "Non-ascii: :smile:",
        ":smile: - a gemoji",
        "smile---a-gemoji",
    ),
    ("Gemoji (1)", ":ok: No underscore", "ok-no-underscore"),
    ("Gemoji (2)", ":ok_hand: Single", "ok_hand-single"),
    (
        "Gemoji (3)",
        ":ok_hand::hatched_chick: Two in a row with no spaces",
        "ok_handhatched_chick-two-in-a-row-with-no-spaces",
    ),
    (
        "Gemoji (4)",
        ":ok_hand: :hatched_chick: Two in a row",
        "ok_hand-hatched_chick-two-in-a-row",
    ),
];

#[test]
fn the_slug_rule_matches_the_upstream_ascii_fixtures() {
    let mut slugger = Slugger::default();

    let observed: Vec<String> = UPSTREAM_ASCII_ROWS
        .iter()
        .map(|(name, input, _)| format!("{name}: {}", slugger.slug(input)))
        .collect();

    let expected: Vec<String> = UPSTREAM_ASCII_ROWS
        .iter()
        .map(|(name, _, slug)| format!("{name}: {slug}"))
        .collect();
    assert_eq!(UPSTREAM_ASCII_ROWS.len(), 32);
    assert_eq!(observed, expected);
}

#[test]
fn the_slug_rule_matches_this_repos_heading_shapes() {
    // One slugger, in order: the last row repeats the one before it.
    let rows = [
        (
            "Config schema version (`version`)",
            "config-schema-version-version",
        ),
        (
            "Getting started: provider + model + alias",
            "getting-started-provider--model--alias",
        ),
        (
            "Model prices (`[models.X.pricing]`)",
            "model-prices-modelsxpricing",
        ),
        (
            "Same-target retry counts (`[retry.classes]`)",
            "same-target-retry-counts-retryclasses",
        ),
        (
            "DeepSeek /anthropic and similar: context_management beta emulation",
            "deepseek-anthropic-and-similar-context_management-beta-emulation",
        ),
        ("Tests", "tests"),
        ("Tests", "tests-1"),
    ];
    let mut slugger = Slugger::default();

    let observed: Vec<(&str, String)> = rows
        .iter()
        .map(|(heading, _)| (*heading, slugger.slug(heading)))
        .collect();

    let expected: Vec<(&str, String)> = rows
        .iter()
        .map(|(heading, slug)| (*heading, (*slug).to_string()))
        .collect();
    assert_eq!(observed, expected);
}

/// Every `(page, anchor)` a markdown link in `text` names, for links whose
/// target starts with `prefix` (`docs/` for the changelog, `#` in-page).
fn linked_anchors(text: &str, prefix: &str) -> Vec<(String, String)> {
    let opener = format!("]({prefix}");
    text.match_indices(&opener)
        .filter_map(|(at, _)| {
            let target = &text[at + 2..];
            let target = &target[..target.find([')', ' '])?];
            let (page, anchor) = target.split_once('#')?;
            Some((
                page.trim_start_matches("docs/").to_string(),
                anchor.to_string(),
            ))
        })
        .collect()
}

/// `CHANGELOG.md` and every repo-root `CHANGELOG-*.md` archive of an older
/// release's detailed log, sorted by name.
fn changelog_files(root: &Path) -> Vec<String> {
    let mut archives: Vec<String> = std::fs::read_dir(root)
        .expect("read the repository root")
        .map(|entry| entry.expect("read a repository root entry"))
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| {
            name.strip_prefix("CHANGELOG-")
                .and_then(|rest| rest.strip_suffix(".md"))
                .is_some()
        })
        .collect();
    archives.sort();
    std::iter::once("CHANGELOG.md".to_string())
        .chain(archives)
        .collect()
}

#[test]
fn the_slug_rule_resolves_the_anchors_the_repo_already_links() {
    // Arrange
    let root = repo_root();
    let read = |path: &str| {
        std::fs::read_to_string(root.join(path)).unwrap_or_else(|err| panic!("read {path}: {err}"))
    };
    let configuration = read("docs/CONFIGURATION.md");
    let contents = configuration
        .split_once("\n## Contents\n")
        .and_then(|(_, rest)| rest.split_once("\n## ").map(|(contents, _)| contents))
        .expect("CONFIGURATION.md has a Contents section");
    let mut links: Vec<(String, String)> = changelog_files(&root)
        .iter()
        .flat_map(|name| linked_anchors(&read(name), "docs/"))
        .collect();
    let changelog_links = links.len();
    links.extend(
        linked_anchors(contents, "#")
            .into_iter()
            .map(|(_, anchor)| ("CONFIGURATION.md".to_string(), anchor)),
    );

    // Act
    let unresolved: Vec<String> = links
        .iter()
        .filter(|(page, anchor)| {
            let markdown = read(&format!("docs/{page}"));
            !anchored_headings(&markdown)
                .iter()
                .any(|(_, slug)| slug == anchor)
        })
        .map(|(page, anchor)| format!("{page}#{anchor}"))
        .collect();

    // Assert: both sources contributed links, and every one resolves.
    assert!(
        changelog_links > 10,
        "only {changelog_links} changelog links"
    );
    assert!(
        links.len() - changelog_links > 20,
        "Contents yielded too few links"
    );
    assert_eq!(unresolved, Vec::<String>::new());
}

#[test]
fn headings_inside_fenced_code_are_not_headings() {
    let markdown = "# One\n```toml\n# not a heading\n```\n~~~~\n## nor this\n~~~\n~~~~\n\
                    ## Two ##\n    # indented code\n#no-space\n";

    assert_eq!(headings(markdown), vec!["One", "Two"]);
}

const PAGE: &str = "# A heading\n\n## Caf\u{e9}\n\n```\n# Fenced\n```\n";

/// A one-crate tree whose `lib.rs` is `lib`, with a `docs/PAGE.md` beside
/// it, a `#[cfg(test)]` sidecar holding `sidecar`, and a manifest that
/// inherits the workspace version unless `inherits` is false.
fn planted_tree(root: &Path, lib: &str, sidecar: &str, inherits: bool) {
    let write = |path: &Path, text: &str| {
        std::fs::create_dir_all(path.parent().expect("a fixture file has a parent"))
            .expect("create fixture directory");
        std::fs::write(path, text).expect("write fixture file");
    };
    let version = if inherits {
        "version.workspace = true"
    } else {
        "version = \"1.0.0\""
    };
    write(
        &root.join("crates/app/Cargo.toml"),
        &format!("[package]\nname = \"app\"\n{version}\n\n[dependencies]\n"),
    );
    write(
        &root.join("crates/app/src/lib.rs"),
        &format!("{lib}\n#[cfg(test)]\n#[path = \"lib_tests.rs\"]\nmod lib_tests;\n"),
    );
    write(&root.join("crates/app/src/lib_tests.rs"), sidecar);
    write(&root.join("docs/PAGE.md"), PAGE);
}

/// (row, lib.rs, sidecar, inherits, calls found, problem substrings)
type PlantedRow<'a> = (&'a str, String, &'a str, bool, usize, Vec<&'a str>);

#[test]
fn planted_trees_report_exactly_the_defects_they_carry() {
    let good = "doc_link!(\"PAGE.md\", \"a-heading\")";
    let rows: Vec<PlantedRow<'_>> = vec![
        (
            "plain call",
            format!("pub const L: &str = {good};"),
            "",
            true,
            1,
            vec![],
        ),
        (
            "qualified call in concat",
            "pub const L: &str = concat!(\"see \", routectl_core::doc_link!(\"PAGE.md\", \
             \"a-heading\"));"
                .into(),
            "",
            true,
            1,
            vec![],
        ),
        (
            "call in a tracing macro",
            format!("pub fn f() {{ tracing::warn!(x = 1, \"see {{}}\", {good}); }}"),
            "",
            true,
            1,
            vec![],
        ),
        (
            "non-literal argument",
            "pub const L: &str = doc_link!(PAGE, \"a-heading\");".into(),
            "",
            true,
            1,
            vec!["must take two string literals"],
        ),
        (
            "anchor of no heading",
            "pub const L: &str = doc_link!(\"PAGE.md\", \"fenced\");".into(),
            "",
            true,
            1,
            vec!["PAGE.md#fenced: no heading"],
        ),
        (
            "missing page",
            "pub const L: &str = doc_link!(\"GONE.md\", \"a-heading\");".into(),
            "",
            true,
            1,
            vec!["cannot read docs/GONE.md"],
        ),
        (
            "non-ASCII heading",
            "pub const L: &str = doc_link!(\"PAGE.md\", \"caf\u{e9}\");".into(),
            "",
            true,
            1,
            vec!["is not ASCII"],
        ),
        (
            "crate off the workspace version",
            format!("pub const L: &str = {good};"),
            "",
            false,
            1,
            vec!["version.workspace = true"],
        ),
        (
            "docs path in a message",
            "pub const M: &str = \"See docs/LOGGING.md.\";".into(),
            "",
            true,
            0,
            vec!["\"See docs/LOGGING.md.\" names a .md file"],
        ),
        (
            "bare page name in a message",
            "pub const M: &str = \"see CLAUDE.md for more\";".into(),
            "",
            true,
            0,
            vec!["names a .md file"],
        ),
        (
            "docs path inside format",
            "pub fn f() -> String { format!(\"{}\", \"docs/X.md#a\") }".into(),
            "",
            true,
            0,
            vec!["names a .md file"],
        ),
        (
            "docs path in an error attribute",
            "#[derive(Debug)]\npub enum E {\n    #[error(\"see docs/X.md\")]\n    A,\n}".into(),
            "",
            true,
            0,
            vec!["names a .md file"],
        ),
        (
            "hand-built blob URL",
            format!("pub const U: &str = \"https://{BLOB_URL}v1/docs/PAGE.md\";"),
            "",
            true,
            0,
            vec!["names a .md file", "builds a docs URL by hand"],
        ),
        (
            "docs path only in test code and doc comments",
            "/// See docs/X.md.\npub fn f() {}\n#[cfg(test)]\nmod tests {\n    \
             const M: &str = \"docs/X.md\";\n}\n#[cfg(all(test, unix))]\nfn g() { \
             let _ = \"CLAUDE.md\"; }\npub const F: &str = include_str!(\"../../../docs/PAGE.md\");"
                .into(),
            "const M: &str = \"docs/X.md\";",
            true,
            0,
            vec![],
        ),
        (
            "plain import then call by name",
            format!("use routectl_core::doc_link;\npub const L: &str = {good};"),
            "",
            true,
            1,
            vec![],
        ),
        (
            "renamed import",
            "use routectl_core::doc_link as dl;\npub const L: &str = dl!(\"PAGE\", \"nope\");"
                .into(),
            "",
            true,
            0,
            vec!["`use .. doc_link as dl` renames the macro; call doc_link! by name"],
        ),
        (
            "renamed import inside a group",
            "use routectl_core::{doc_link as x, *};\npub const L: &str = x!(\"PAGE\", \"nope\");"
                .into(),
            "",
            true,
            0,
            vec!["`use .. doc_link as x` renames the macro"],
        ),
        (
            "re-export outside the defining crate",
            "pub use routectl_core::doc_link;".into(),
            "",
            true,
            0,
            vec!["`pub use .. doc_link` re-exports the macro"],
        ),
        (
            "a near miss is not a page name",
            "pub const M: &str = \"version 1.md5 hash and .md alone\";".into(),
            "",
            true,
            0,
            vec![],
        ),
    ];

    let mut failures = Vec::new();
    for (row, lib, sidecar, inherits, want_calls, want_problems) in &rows {
        let root = tempfile::TempDir::new().expect("tempdir");
        planted_tree(root.path(), lib, sidecar, *inherits);

        let scan = scan_tree(&root.path().join("crates"), &root.path().join("docs"))
            .unwrap_or_else(|err| panic!("{row}: the scan runs: {err}"));

        let matches = scan.calls.len() == *want_calls
            && scan.problems.len() == want_problems.len()
            && want_problems
                .iter()
                .all(|want| scan.problems.iter().any(|got| got.contains(want)));
        if !matches {
            failures.push(format!(
                "{row}: calls {} (want {want_calls}), problems {:?} (want {want_problems:?})",
                scan.calls.len(),
                scan.problems
            ));
        }
    }
    assert_eq!(failures, Vec::<String>::new());
}

/// (row, manifest text after `[package]`, extra source files, calls found or
/// the walk error substring)
type ManifestRow<'a> = (&'a str, &'a str, &'a [&'a str], Result<usize, &'a str>);

#[test]
fn a_manifest_target_the_walk_does_not_root_at_fails_the_scan() {
    let call = "pub const L: &str = doc_link!(\"PAGE.md\", \"a-heading\");\nfn main() {}\n";
    let rows: Vec<ManifestRow<'_>> = vec![
        ("no targets declared", "", &[], Ok(1)),
        (
            "bin at the default path",
            "[[bin]]\nname = \"app\"\npath = \"src/main.rs\"\n",
            &["src/main.rs"],
            Ok(2),
        ),
        (
            "lib at the default path",
            "[lib]\npath = \"src/lib.rs\"\n",
            &[],
            Ok(1),
        ),
        (
            "bin in its own directory",
            "",
            &["src/bin/tool/main.rs"],
            Ok(2),
        ),
        (
            "bin at another path",
            "[[bin]]\nname = \"app\"\npath = \"src/other.rs\"\n",
            &["src/other.rs"],
            Err("points a bin target at \"src/other.rs\""),
        ),
        (
            "lib at another path",
            "[lib]\npath = \"src/core.rs\"\n",
            &["src/core.rs"],
            Err("points a lib target at \"src/core.rs\""),
        ),
        ("bin discovery off", "", &[], Err("sets `autobins = false`")),
        ("lib discovery off", "", &[], Err("sets `autolib = false`")),
    ];

    let mut failures = Vec::new();
    for (row, targets, extra, want) in &rows {
        let root = tempfile::TempDir::new().expect("tempdir");
        planted_tree(root.path(), call, "", true);
        let crate_dir = root.path().join("crates/app");
        let switch = match *row {
            "bin discovery off" => "autobins = false\n",
            "lib discovery off" => "autolib = false\n",
            _ => "",
        };
        std::fs::write(
            crate_dir.join("Cargo.toml"),
            format!("[package]\nname = \"app\"\nversion.workspace = true\n{switch}\n{targets}"),
        )
        .expect("write manifest");
        for file in *extra {
            let path = crate_dir.join(file);
            std::fs::create_dir_all(path.parent().expect("a fixture file has a parent"))
                .expect("create fixture directory");
            std::fs::write(&path, call).expect("write fixture file");
        }

        let got = scan_tree(&root.path().join("crates"), &root.path().join("docs"))
            .map(|scan| scan.calls.len());

        let matches = match (&got, want) {
            (Ok(calls), Ok(want_calls)) => calls == want_calls,
            (Err(err), Err(want_err)) => err.contains(want_err),
            _ => false,
        };
        if !matches {
            failures.push(format!("{row}: got {got:?}, want {want:?}"));
        }
    }
    assert_eq!(failures, Vec::<String>::new());
}
