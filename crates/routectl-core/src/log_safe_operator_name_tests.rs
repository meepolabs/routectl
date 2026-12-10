//! Terminal-safe rendering of operator-written names.

use std::borrow::Cow;

use super::{MAX_PROVIDER_NAME_BYTES, render_operator_name, render_operator_text};

fn has_terminal_control(s: &str) -> bool {
    s.chars().any(char::is_control)
}

#[test]
fn a_name_at_the_byte_ceiling_renders_unchanged() {
    let name = "p".repeat(MAX_PROVIDER_NAME_BYTES);

    let rendered = render_operator_name(&name);

    assert_eq!(rendered, name);
}

#[test]
fn a_name_over_the_byte_ceiling_renders_only_its_byte_count() {
    // Arrange: one byte over, built from a letter absent from the placeholder
    // wording so any echoed byte of the name shows up.
    let name = "q".repeat(MAX_PROVIDER_NAME_BYTES + 1);

    // Act
    let rendered = render_operator_name(&name);

    // Assert
    assert!(rendered.contains("129"), "{rendered}");
    assert!(!rendered.contains('q'), "{rendered}");
}

#[test]
fn the_byte_ceiling_counts_bytes_not_characters() {
    // 65 two-byte characters: 130 bytes, fewer than 128 characters.
    let name = "\u{e9}".repeat(MAX_PROVIDER_NAME_BYTES / 2 + 1);
    assert!(name.chars().count() <= MAX_PROVIDER_NAME_BYTES);

    let rendered = render_operator_name(&name);

    assert!(rendered.contains("130"), "{rendered}");
    assert!(!rendered.contains('\u{e9}'), "{rendered}");
}

#[test]
fn control_characters_and_escape_sequences_leave_no_control_byte() {
    let rows: &[(&str, &str, &str)] = &[
        ("newline", "work\nfake line", "workfake line"),
        ("carriage return", "work\rover", "workover"),
        ("tab", "work\tname", "workname"),
        ("delete", "work\u{7f}name", "workname"),
        ("c1 next-line", "work\u{85}name", "workname"),
        ("ansi color", "\u{1b}[31mwork\u{1b}[0m", "work"),
        ("c1 csi", "\u{9b}2Jwork", "work"),
        ("bare escape", "work\u{1b}name", "workname"),
    ];
    for (label, input, expected) in rows {
        let rendered = render_operator_name(input);

        assert!(!has_terminal_control(&rendered), "{label}: {rendered:?}");
        assert_eq!(rendered, *expected, "{label}");
    }
}

#[test]
fn bidi_zero_width_and_other_invisible_characters_are_removed() {
    let rows: &[(&str, &str, &str)] = &[
        ("left-to-right embedding", "work\u{202a}seat", "workseat"),
        ("right-to-left embedding", "work\u{202b}seat", "workseat"),
        ("pop directional formatting", "work\u{202c}seat", "workseat"),
        ("left-to-right override", "work\u{202d}seat", "workseat"),
        ("right-to-left override", "work\u{202e}seat", "workseat"),
        ("left-to-right isolate", "work\u{2066}seat", "workseat"),
        ("right-to-left isolate", "work\u{2067}seat", "workseat"),
        ("first strong isolate", "work\u{2068}seat", "workseat"),
        ("pop directional isolate", "work\u{2069}seat", "workseat"),
        ("left-to-right mark", "work\u{200e}seat", "workseat"),
        ("right-to-left mark", "work\u{200f}seat", "workseat"),
        ("arabic letter mark", "work\u{61c}seat", "workseat"),
        ("zero width space", "work\u{200b}seat", "workseat"),
        ("zero width non-joiner", "work\u{200c}seat", "workseat"),
        ("zero width joiner", "work\u{200d}seat", "workseat"),
        ("word joiner", "work\u{2060}seat", "workseat"),
        ("function application", "work\u{2061}seat", "workseat"),
        ("invisible times", "work\u{2062}seat", "workseat"),
        ("invisible separator", "work\u{2063}seat", "workseat"),
        ("invisible plus", "work\u{2064}seat", "workseat"),
        ("byte order mark", "work\u{feff}seat", "workseat"),
        ("soft hyphen", "work\u{ad}seat", "workseat"),
        ("variation selector", "work\u{fe0f}seat", "workseat"),
        ("line separator", "work\u{2028}seat", "workseat"),
        ("tag character", "work\u{e0041}seat", "workseat"),
        (
            "override reordering the rest renders in logical order",
            "invoice\u{202e}fdp.exe",
            "invoicefdp.exe",
        ),
        (
            "escape, override and zero width together",
            "\u{1b}[31mwo\u{202e}rk\u{200b}seat",
            "workseat",
        ),
    ];
    for (label, input, expected) in rows {
        let rendered = render_operator_name(input);

        assert_eq!(rendered, *expected, "{label}");
    }
}

#[test]
fn printable_names_pass_through_unchanged_and_borrowed() {
    let rows: &[(&str, &str)] = &[
        ("ascii with punctuation", "anthropic-work#seat_1 (eu)"),
        ("accented latin", "caf\u{e9}-seat"),
        ("cjk", "\u{65e5}\u{672c}-\u{5ea7}\u{5e2d}"),
        ("emoji", "seat-\u{1f600}"),
        ("no-break space", "work\u{a0}seat"),
    ];
    for (label, input) in rows {
        let rendered = render_operator_name(input);

        assert_eq!(rendered, *input, "{label}");
        assert!(matches!(rendered, Cow::Borrowed(_)), "{label}");
    }
}

#[test]
fn a_dirty_name_is_owned() {
    assert!(matches!(render_operator_name("dirty\nname"), Cow::Owned(_)));
}

#[test]
fn operator_text_strips_controls_and_keeps_its_length() {
    let long = format!("{}\u{1b}[31m", "p".repeat(MAX_PROVIDER_NAME_BYTES * 2));

    let rendered = render_operator_text(&long);

    assert_eq!(rendered, "p".repeat(MAX_PROVIDER_NAME_BYTES * 2));
}
