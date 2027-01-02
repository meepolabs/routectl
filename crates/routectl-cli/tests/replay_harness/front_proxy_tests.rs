use std::{collections::BTreeSet, fs};

use tempfile::tempdir;

use crate::common::replay::{
    front_proxy::{
        MITM_PIN_CONST, MITM_PIN_ENFORCER_SYMBOL, MITM_PIN_SITE_PATH, PinError, SETTLED_PIN,
        front_proxy_reachability, mitm_pin_site_path, mitm_pinned_host, mitm_pinned_host_at,
        parse_mitm_pinned_host, reachability_for_pin,
    },
    lane::{INGRESS_IDS, resolve_site_symbol},
};

/// The committed pin must be derivable at all: every assertion below
/// that walks it would be vacuous against an unreadable source.
#[test]
fn the_committed_proxy_source_declares_the_mitm_host_pin() {
    let host = mitm_pinned_host().expect("the MITM host pin must be derivable from source");

    assert!(
        host.contains('.') && !host.contains('/'),
        "pin `{host}` does not look like a bare host",
    );
    assert_eq!(
        host,
        routectl_cli::proxy::pin::MITM_HOST,
        "the parsed declaration is the compiled pin",
    );
}

/// The pinned origin is exactly `https://<derived host>`: scheme https,
/// default port, no path. Read from the same pin site as the host, so a
/// changed scheme, host or trailing path fails here.
#[test]
fn the_committed_pin_origin_is_https_on_the_derived_host_with_no_path() {
    let host = mitm_pinned_host().expect("the pin must be derivable");

    assert_eq!(
        routectl_cli::proxy::pin::MITM_UPSTREAM_ORIGIN,
        format!("https://{host}"),
    );
    assert_eq!(host, SETTLED_PIN.0);
}

/// The reachable set is EXACTLY `{anthropic}`, asserted as a set over
/// the declared ingress vocabulary rather than as a membership check:
/// a `contains` assertion would stay green if a second ingress
/// silently became reachable.
#[test]
fn the_reachable_ingress_set_over_the_declared_vocabulary_is_exactly_anthropic() {
    let reachable: BTreeSet<&str> = INGRESS_IDS
        .iter()
        .copied()
        .filter(|ingress| {
            front_proxy_reachability(ingress)
                .expect("the pin must be derivable")
                .is_reachable()
        })
        .collect();

    assert_eq!(reachable, BTreeSet::from(["anthropic"]));
}

#[test]
fn every_unreachable_ingress_reason_names_the_pinned_host_and_the_enforcer() {
    let host = mitm_pinned_host().expect("the pin must be derivable");
    let unreachable: Vec<&str> = INGRESS_IDS
        .iter()
        .copied()
        .filter(|ingress| *ingress != "anthropic")
        .collect();

    assert!(
        !unreachable.is_empty(),
        "the declared ingress vocabulary has no non-Anthropic member, so this \
         assertion would be vacuous",
    );
    for ingress in unreachable {
        let verdict = front_proxy_reachability(ingress).expect("the pin must be derivable");

        let reason = verdict
            .reason()
            .unwrap_or_else(|| panic!("`{ingress}` reported reachable"));
        assert!(
            reason.contains(&host),
            "reason for `{ingress}` does not name the pinned host `{host}`: {reason}",
        );
        assert!(
            reason.contains(MITM_PIN_ENFORCER_SYMBOL),
            "reason for `{ingress}` does not name `{MITM_PIN_ENFORCER_SYMBOL}`: {reason}",
        );
        assert!(
            reason.contains(ingress),
            "reason does not name the ingress it is about: {reason}",
        );
    }
}

/// The verdict is keyed on the PARSED pin, not on a constant baked
/// into the caller: a pin that is not the settled one is a loud error
/// for every ingress, including the otherwise-reachable one. This is
/// the control that a hand-listed exclusion set would fail -- such a
/// list would keep answering `anthropic` regardless of the pin.
#[test]
fn a_pin_that_is_not_the_settled_host_errors_for_every_ingress() {
    for ingress in INGRESS_IDS {
        let err = reachability_for_pin(ingress, "api.openai.com").unwrap_err();

        match &err {
            PinError::PinHostUnexpected { host, expected } => {
                assert_eq!(host, "api.openai.com");
                assert_eq!(expected, SETTLED_PIN.0);
            }
            other => panic!("expected PinHostUnexpected for `{ingress}`, got {other:?}"),
        }
    }
}

/// Positive control for the arm above: the settled pin itself must
/// NOT error, so the host check cannot be tightened into rejecting
/// the one value the derivation exists to serve.
#[test]
fn the_settled_pin_resolves_without_error() {
    for ingress in INGRESS_IDS {
        assert!(
            reachability_for_pin(ingress, SETTLED_PIN.0).is_ok(),
            "the settled pin must resolve for `{ingress}`",
        );
    }
}

/// The committed source's pin must BE the settled host. If the
/// production pin ever moves, this is the test that says so in one
/// line instead of leaving the derivation quietly wrong.
#[test]
fn the_committed_pin_is_the_settled_host() {
    let host = mitm_pinned_host().expect("the pin must be derivable");

    assert_eq!(host, SETTLED_PIN.0);
}

/// The reason strings cite the pin's enforcer by name, so that
/// symbol must actually be defined where they point. The paired
/// negative proves the citation check is falsifiable rather than
/// satisfied by any file that happens to be readable.
#[test]
fn the_cited_enforcer_resolves_in_the_cited_file_and_a_bogus_symbol_does_not() {
    assert!(
        resolve_site_symbol(MITM_PIN_ENFORCER_SYMBOL, MITM_PIN_SITE_PATH).is_ok(),
        "`{MITM_PIN_ENFORCER_SYMBOL}` is not defined in {MITM_PIN_SITE_PATH}, so every \
         reason string cites a symbol a reader cannot find",
    );
    assert!(
        resolve_site_symbol("listener_config_that_does_not_exist", MITM_PIN_SITE_PATH).is_err(),
    );
}

/// FAIL-CLOSED: a source carrying no such constant errors rather than
/// returning a default host.
#[test]
fn fails_closed_against_a_source_that_declares_no_pin() {
    let tmp = tempdir().unwrap();
    let stub = tmp.path().join("pin.rs");
    fs::write(
        &stub,
        "// mentions MITM_HOST in prose only\n\
         pub fn listener_config() {}\n",
    )
    .unwrap();

    let err = mitm_pinned_host_at(&stub).unwrap_err();

    assert!(
        matches!(err, PinError::PinNotDeclared { .. }),
        "expected PinNotDeclared, got {err:?}",
    );
}

/// Positive control for the parse: the real declaration shape must
/// read, including the doc comment that names the constant right
/// above it, so the narrowing below cannot be tightened into
/// rejecting the line it exists to read.
#[test]
fn parses_the_real_declaration_shape() {
    let text = format!(
        "/// Doc comment naming {MITM_PIN_CONST}.\n\
         const {MITM_PIN_CONST}: &str = \"api.anthropic.com\";\n"
    );

    let host = parse_mitm_pinned_host(&text, "pin.rs").unwrap();

    assert_eq!(host, "api.anthropic.com");
}

/// The parse must read the COMMITTED file, not merely a hand-built
/// approximation of it: this is what pins the two together.
#[test]
fn parses_the_committed_source_to_the_same_host_as_the_real_declaration() {
    let path = mitm_pin_site_path().expect("the workspace must resolve");

    let host = mitm_pinned_host_at(&path).expect("the committed source must parse");

    assert_eq!(host, "api.anthropic.com");
}

/// Non-code copies of the declaration are NOT declarations. Each
/// stanza is a shape that a line-anchored textual match would have
/// accepted, so a moved production pin could have resolved to stale
/// text instead of failing loudly.
#[test]
fn a_non_code_copy_of_the_declaration_is_not_a_declaration() {
    let decl = format!("const {MITM_PIN_CONST}: &str = \"api.anthropic.com\";");
    let cases = [
        ("block comment", format!("/*\n{decl}\n*/\n")),
        // Rust block comments NEST, so the inner `*/` closes only the
        // inner comment and the declaration is still commented out. A
        // scanner treating comments as non-nesting reads it as code.
        (
            "after a nested block comment",
            format!("/* /* */ \n{decl}\n */\n"),
        ),
        (
            "raw string",
            format!("const DOC: &str = r#\"\n{decl}\n\"#;\n"),
        ),
        (
            "nested test-module const",
            format!("#[cfg(test)]\nmod tests {{\n    {decl}\n}}\n"),
        ),
        (
            "nested fn body",
            format!("fn helper() {{\n    {decl}\n}}\n"),
        ),
    ];

    for (label, text) in cases {
        let err = match parse_mitm_pinned_host(&text, "pin.rs") {
            Ok(host) => panic!("{label} copy parsed as the pin: {host}"),
            Err(err) => err,
        };

        assert!(
            matches!(err, PinError::PinNotDeclared { .. }),
            "expected PinNotDeclared for the {label} copy, got {err:?}",
        );
    }
}

/// Non-code text must not DESYNC the scan either. Each stanza puts
/// brace-ish or comment-ish content somewhere the walk would
/// misread it -- an unbalanced brace in a raw string, a `*/` in a
/// plain string, an escaped quote -- ahead of the REAL declaration,
/// which must still resolve. The complementary failure to the
/// false-positive controls above: a desynced walk hides a real pin.
#[test]
fn non_code_text_ahead_of_the_declaration_does_not_desync_the_scan() {
    let decl = format!("const {MITM_PIN_CONST}: &str = \"api.anthropic.com\";");
    let cases = [
        (
            "unbalanced brace in a raw string",
            format!("const T: &str = r#\"{{ unclosed \"#;\n{decl}\n"),
        ),
        (
            "raw string holding a quote and a hash",
            format!("const T: &str = r#\"a \" b #\"#;\n{decl}\n"),
        ),
        (
            "comment closer inside a plain string",
            format!("const T: &str = \"*/ not a comment\";\n{decl}\n"),
        ),
        (
            "escaped quote in a plain string",
            format!("const T: &str = \"say \\\" then {{\";\n{decl}\n"),
        ),
    ];

    for (label, text) in cases {
        let host = parse_mitm_pinned_host(&text, "pin.rs")
            .unwrap_or_else(|e| panic!("{label} hid the real declaration: {e}"));

        assert_eq!(host, "api.anthropic.com", "case: {label}");
    }
}

/// A non-code copy alongside the REAL declaration must not make the
/// pin ambiguous: the real one still resolves, alone.
#[test]
fn a_commented_out_copy_beside_the_real_declaration_leaves_one_pin() {
    let decl = format!("const {MITM_PIN_CONST}: &str = \"api.anthropic.com\";");
    let text = format!("/*\n{decl}\n*/\n{decl}\n");

    let host = parse_mitm_pinned_host(&text, "pin.rs").unwrap();

    assert_eq!(host, "api.anthropic.com");
}

#[test]
fn fails_closed_when_the_source_cannot_be_read() {
    let tmp = tempdir().unwrap();
    let missing = tmp.path().join("absent.rs");

    let err = mitm_pinned_host_at(&missing).unwrap_err();

    assert!(
        matches!(err, PinError::SourceUnreadable { .. }),
        "expected SourceUnreadable, got {err:?}",
    );
}

#[test]
fn fails_closed_when_two_declarations_compete() {
    let text = format!(
        "const {MITM_PIN_CONST}: &str = \"api.anthropic.com\";\n\
         const {MITM_PIN_CONST}: &str = \"api.example.com\";\n"
    );

    let err = parse_mitm_pinned_host(&text, "pin.rs").unwrap_err();

    assert!(
        matches!(err, PinError::PinAmbiguous { count: 2, .. }),
        "expected PinAmbiguous with count 2, got {err:?}",
    );
}

#[test]
fn fails_closed_when_the_declaration_pins_an_empty_host() {
    let text = format!("const {MITM_PIN_CONST}: &str = \"\";\n");

    let err = parse_mitm_pinned_host(&text, "pin.rs").unwrap_err();

    assert!(
        matches!(err, PinError::PinEmpty { .. }),
        "expected PinEmpty, got {err:?}",
    );
}

/// Degenerate hosts are unexpected pins like any other, never a
/// shape to reason about.
#[test]
fn fails_closed_on_a_degenerate_pinned_host() {
    for host in ["localhost", "", ".", "anthropic.com.evil.test"] {
        let err = reachability_for_pin("anthropic", host).unwrap_err();

        assert!(
            matches!(err, PinError::PinHostUnexpected { .. }),
            "expected PinHostUnexpected for {host:?}, got {err:?}",
        );
    }
}
