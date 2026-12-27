// The style contract: every color token has a light value, no rule paints a
// raw color, and the motion and series tokens hold the limits the page's
// direction sets. `include!`d into a child module of `page::tests`, so the
// helpers there (`style`, `strip_css_comments`, `compact`) are in scope; do
// not add `use` lines here.

use std::collections::BTreeMap;

/// One CSS declaration and the block preludes enclosing it, outermost first
/// (`["@media (prefers-color-scheme: light)", ":root"]`).
#[derive(Debug)]
struct Decl {
    context: Vec<String>,
    prop: String,
    value: String,
}

/// Every declaration in `css` (comments stripped). A segment ending in `{` is
/// a block prelude; one ending in `;` or `}` inside a block is a declaration.
/// Quoted strings, with their backslash escapes, are skipped so
/// `content: ";"` stays one value.
fn css_decls(css: &str) -> Vec<Decl> {
    let src = strip_css_comments(css);
    let mut decls = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut seg = String::new();
    let mut chars = src.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' | '\'' => {
                seg.push(c);
                while let Some(q) = chars.next() {
                    seg.push(q);
                    if q == '\\' {
                        seg.extend(chars.next());
                    } else if q == c {
                        break;
                    }
                }
            }
            '{' => {
                stack.push(seg.trim().to_string());
                seg.clear();
            }
            ';' | '}' => {
                if let Some((prop, value)) = seg.split_once(':')
                    && !stack.is_empty()
                {
                    decls.push(Decl {
                        context: stack.clone(),
                        prop: prop.trim().to_string(),
                        value: value.trim().to_string(),
                    });
                }
                seg.clear();
                if c == '}' {
                    stack.pop();
                }
            }
            _ => seg.push(c),
        }
    }
    decls
}

const COLOR_FUNCTIONS: &[&str] = &[
    "rgb",
    "rgba",
    "hsl",
    "hsla",
    "hwb",
    "lab",
    "lch",
    "oklab",
    "oklch",
    "color",
    "color-mix",
];

/// The first raw color literal in a declaration value: a hex color or a CSS
/// color function. `var(...)`, `transparent` and `currentColor` are not raw.
fn raw_color_literal(value: &str) -> Option<String> {
    let lower = value.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    for (i, _) in lower.match_indices('#') {
        let digits = bytes[i + 1..]
            .iter()
            .take_while(|b| b.is_ascii_hexdigit())
            .count();
        let ends_word = bytes
            .get(i + 1 + digits)
            .is_none_or(|b| !(b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_'));
        if matches!(digits, 3 | 4 | 6 | 8) && ends_word {
            return Some(lower[i..i + 1 + digits].to_string());
        }
    }
    for (i, _) in lower.match_indices('(') {
        let name_start = lower[..i]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .map_or(0, |p| p + 1);
        let name = &lower[name_start..i];
        if COLOR_FUNCTIONS.contains(&name) {
            return Some(format!("{name}("));
        }
    }
    None
}

fn is_dark_root(d: &Decl) -> bool {
    d.context.len() == 1 && d.context[0] == ":root"
}

fn is_light_root(d: &Decl) -> bool {
    d.context.len() == 2
        && d.context[0].starts_with("@media")
        && compact(&d.context[0]).contains("prefers-color-scheme:light")
        && d.context[1] == ":root"
}

/// Custom properties the top-level `:root` gives a raw color literal that
/// the light `:root` never re-declares. A `var()` alias carries no literal,
/// so it follows its target into the light theme and is never reported.
fn color_tokens_without_light_value(css: &str) -> Vec<String> {
    let decls = css_decls(css);
    let light: Vec<&str> = decls
        .iter()
        .filter(|d| is_light_root(d))
        .map(|d| d.prop.as_str())
        .collect();
    decls
        .iter()
        .filter(|d| is_dark_root(d) && d.prop.starts_with("--"))
        .filter(|d| raw_color_literal(&d.value).is_some())
        .filter(|d| !light.contains(&d.prop.as_str()))
        .map(|d| d.prop.clone())
        .collect()
}

/// `<prop>: <value>` for every declaration that is not a custom property and
/// still carries a raw color literal.
fn raw_colors_outside_tokens(css: &str) -> Vec<String> {
    css_decls(css)
        .into_iter()
        .filter(|d| !d.prop.starts_with("--"))
        .filter(|d| raw_color_literal(&d.value).is_some())
        .map(|d| format!("{}: {}", d.prop, d.value))
        .collect()
}

/// The custom properties as one theme resolves them: the top-level `:root`,
/// overlaid with the light `:root` when `light`.
fn theme_tokens(css: &str, light: bool) -> BTreeMap<String, String> {
    let mut tokens = BTreeMap::new();
    for d in css_decls(css) {
        if d.prop.starts_with("--") && (is_dark_root(&d) || (light && is_light_root(&d))) {
            tokens.insert(d.prop, d.value);
        }
    }
    tokens
}

/// A token's value with `var(--x)` aliases followed to the literal.
fn resolve<'a>(tokens: &'a BTreeMap<String, String>, name: &str) -> &'a str {
    let mut value = tokens
        .get(name)
        .unwrap_or_else(|| panic!("token {name} is not declared"));
    for _ in 0..8 {
        let Some(target) = value.strip_prefix("var(").and_then(|v| v.strip_suffix(')')) else {
            return value;
        };
        value = tokens
            .get(target.trim())
            .unwrap_or_else(|| panic!("{name} aliases undeclared {target}"));
    }
    panic!("{name} aliases too deep")
}

/// The numbers inside `<fn>(...)`, separators and `/` ignored.
fn fn_args(value: &str, func: &str) -> Vec<f64> {
    let inner = value
        .strip_prefix(&format!("{func}("))
        .and_then(|v| v.strip_suffix(')'))
        .unwrap_or_else(|| panic!("`{value}` is not a {func}() color"));
    inner
        .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.parse::<f64>()
                .unwrap_or_else(|_| panic!("`{s}` in `{value}`"))
        })
        .collect()
}

/// Gamma-encoded sRGB in 0..=1 (clamped) plus alpha, for the forms the
/// tokens use: 6-digit hex, `rgba(r, g, b, a)` and `oklch(L C h)`.
fn srgba(value: &str) -> [f64; 4] {
    if let Some(hex) = value.strip_prefix('#') {
        let channel = |i: usize| f64::from(u8::from_str_radix(&hex[i..i + 2], 16).unwrap()) / 255.0;
        return [channel(0), channel(2), channel(4), 1.0];
    }
    if value.starts_with("rgba(") {
        let a = fn_args(value, "rgba");
        return [a[0] / 255.0, a[1] / 255.0, a[2] / 255.0, a[3]];
    }
    let [l, c, h] = fn_args(value, "oklch")[..] else {
        panic!("`{value}` is not oklch(L C h)");
    };
    let lab = [l, c * h.to_radians().cos(), c * h.to_radians().sin()];
    let lms = [
        [1.0, 0.396_337_777_4, 0.215_803_757_3],
        [1.0, -0.105_561_345_8, -0.063_854_172_8],
        [1.0, -0.089_484_177_5, -1.291_485_548_0],
    ]
    .map(|row| dot(row, lab).powi(3));
    let linear = [
        [4.076_741_662_1, -3.307_711_591_3, 0.230_969_929_2],
        [-1.268_438_004_6, 2.609_757_401_1, -0.341_319_396_5],
        [-0.004_196_086_3, -0.703_418_614_7, 1.707_614_701_0],
    ]
    .map(|row| dot(row, lms));
    let encode = |x: f64| {
        let x = x.clamp(0.0, 1.0);
        if x <= 0.003_130_8 {
            12.92 * x
        } else {
            x.powf(1.0 / 2.4).mul_add(1.055, -0.055)
        }
    };
    [encode(linear[0]), encode(linear[1]), encode(linear[2]), 1.0]
}

/// `fg` alpha-composited over an opaque `bg`.
fn over(fg: [f64; 4], bg: [f64; 4]) -> [f64; 4] {
    let mix = |i: usize| fg[3].mul_add(fg[i], (1.0 - fg[3]) * bg[i]);
    [mix(0), mix(1), mix(2), 1.0]
}

/// WCAG 2.x relative luminance of an opaque sRGB color.
fn relative_luminance(rgb: [f64; 4]) -> f64 {
    let lin = |c: f64| {
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    dot(
        [0.2126, 0.7152, 0.0722],
        [lin(rgb[0]), lin(rgb[1]), lin(rgb[2])],
    )
}

fn dot(row: [f64; 3], v: [f64; 3]) -> f64 {
    row[0].mul_add(v[0], row[1].mul_add(v[1], row[2] * v[2]))
}

fn contrast(a: [f64; 4], b: [f64; 4]) -> f64 {
    let (la, lb) = (relative_luminance(a), relative_luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn hue_of(tokens: &BTreeMap<String, String>, name: &str) -> f64 {
    fn_args(resolve(tokens, name), "oklch")[2]
}

fn hue_distance(a: f64, b: f64) -> f64 {
    let d = (a - b).rem_euclid(360.0);
    d.min(360.0 - d)
}

fn series_names() -> Vec<String> {
    (1..=6).map(|n| format!("--series-{n}")).collect()
}

/// The `(prop, value)` declarations of the first block whose innermost
/// prelude is `selector` inside `outer` (empty for top level).
fn block<'a>(decls: &'a [Decl], outer: &str, selector: &str) -> Vec<(&'a str, &'a str)> {
    decls
        .iter()
        .filter(|d| {
            d.context.last().is_some_and(|s| s == selector)
                && d.context[..d.context.len() - 1].join(" ") == outer
        })
        .map(|d| (d.prop.as_str(), d.value.as_str()))
        .collect()
}

fn ms(value: &str) -> f64 {
    value
        .strip_suffix("ms")
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("`{value}` is not a millisecond duration"))
}

/// The browser's default font size the page's rem sizes are read against.
const DEFAULT_FONT_PX: f64 = 16.0;

/// The size `selector`'s last top-level `font-size` declaration computes to
/// in one theme at the default font, `var(--x)` followed to a `rem` or `px`
/// literal.
fn font_size_px(css: &str, selector: &str, light: bool) -> f64 {
    let decls = css_decls(css);
    let (_, value) = block(&decls, "", selector)
        .into_iter()
        .rfind(|(prop, _)| *prop == "font-size")
        .unwrap_or_else(|| panic!("{selector} declares no font-size"));
    let tokens = theme_tokens(css, light);
    let value = match value.strip_prefix("var(").and_then(|v| v.strip_suffix(')')) {
        Some(name) => resolve(&tokens, name.trim()),
        None => value,
    };
    let number = |unit: &str| value.strip_suffix(unit).and_then(|v| v.parse::<f64>().ok());
    number("rem")
        .map(|rem| rem * DEFAULT_FONT_PX)
        .or_else(|| number("px"))
        .unwrap_or_else(|| panic!("{selector}: `{value}` is not a rem or px size"))
}

#[test]
fn every_color_token_has_a_light_value() {
    let css = style();
    let light_declared: Vec<String> = css_decls(&css)
        .into_iter()
        .filter(is_light_root)
        .map(|d| d.prop)
        .collect();
    for name in ["--bg", "--series-1", "--backdrop"] {
        assert!(
            light_declared.iter().any(|p| p == name),
            "positive control: the scan finds {name} in the light block"
        );
    }

    assert_eq!(color_tokens_without_light_value(&css), Vec::<String>::new());
}

#[test]
fn a_color_token_defined_only_for_dark_is_reported() {
    let css = ":root { --a: #101010; --b: oklch(0.7 0.1 250); --c: var(--a); --d: 4px; }\n\
               @media (prefers-color-scheme: light) { :root { --a: #fefefe; } }";

    assert_eq!(
        color_tokens_without_light_value(css),
        vec!["--b".to_string()]
    );
}

#[test]
fn no_rule_paints_a_raw_color() {
    let css = style();
    assert!(
        css_decls(&css)
            .iter()
            .any(|d| d.prop == "background" && d.value == "var(--accent)"),
        "positive control: the scan reads rule declarations"
    );

    assert_eq!(raw_colors_outside_tokens(&css), Vec::<String>::new());
}

#[test]
fn a_raw_color_in_a_rule_is_reported() {
    let cases = [
        ("hex", ".a { color: #fff; }", "color: #fff"),
        (
            "rgba inside a shorthand",
            ".a { box-shadow: 0 0 0 3px rgba(0, 0, 0, 0.2); }",
            "box-shadow: 0 0 0 3px rgba(0, 0, 0, 0.2)",
        ),
        (
            "keyframe frame",
            "@keyframes k { from { background-color: oklch(0.5 0.1 20); } }",
            "background-color: oklch(0.5 0.1 20)",
        ),
        (
            "hsl",
            "@media (x) { .a { fill: hsl(0 0% 0%) } }",
            "fill: hsl(0 0% 0%)",
        ),
    ];
    for (label, rule, expected) in cases {
        let css = format!(
            ":root {{ --t: #000; }} #modal-host {{ color: var(--t); background: transparent; }} {rule}"
        );

        assert_eq!(
            raw_colors_outside_tokens(&css),
            vec![expected.to_string()],
            "{label}"
        );
    }
}

#[test]
fn the_change_highlight_lasts_400ms_and_fades_only_its_background() {
    let css = style();
    let decls = css_decls(&css);
    for light in [false, true] {
        let dur = ms(resolve(&theme_tokens(&css, light), "--dur-change"));
        assert_eq!(dur, 400.0, "--dur-change (light: {light})");
    }
    let changed = block(&decls, "", ".changed");
    assert_eq!(
        changed,
        vec![("animation", "changefade var(--dur-change) var(--ease)")]
    );
    let frames: Vec<&str> = decls
        .iter()
        .filter(|d| {
            d.context
                .first()
                .is_some_and(|c| c == "@keyframes changefade")
        })
        .map(|d| d.prop.as_str())
        .collect();
    assert!(!frames.is_empty(), "the changefade keyframes exist");
    for prop in frames {
        assert!(
            prop == "background-color" || prop == "opacity",
            "changefade animates `{prop}`"
        );
    }
}

/// The Now tile sub-labels (the tile names, and the keys of a split tile
/// such as In / Out and Read / Write) read at the page's small text size,
/// never below 11 px at the default font, in both themes.
#[test]
fn the_tile_sub_labels_are_at_least_eleven_px() {
    let css = style();
    for selector in [".kpi-label", ".kpi-key"] {
        for light in [false, true] {
            let px = font_size_px(&css, selector, light);

            assert!(px >= 11.0, "{selector} is {px}px (light: {light})");
        }
    }
}

#[test]
fn the_font_size_reader_follows_tokens_and_units() {
    let css = ":root { --small: 0.6rem; --xs: 0.72rem; }\n\
               @media (prefers-color-scheme: light) { :root { --xs: 13px; } }\n\
               .rem { font-size: 0.58rem; } .tok { font-size: var(--xs); }\n\
               .px { color: var(--a); font-size: 10px; } .px { font-size: 12px; }";
    let cases = [
        ("a rem literal", ".rem", false, 9.28),
        ("a token, dark", ".tok", false, 11.52),
        ("a token the light theme overrides", ".tok", true, 13.0),
        ("the later of two declarations", ".px", false, 12.0),
    ];
    for (label, selector, light, expected) in cases {
        let px = font_size_px(css, selector, light);

        assert!((px - expected).abs() < 1e-9, "{label}: {px}");
    }
}

/// The properties that set a size, a space, an offset (a transform's
/// translate included) or a radius: their values come from the tokens.
fn is_size_space_or_radius_prop(prop: &str) -> bool {
    let prefixed = |name: &str| prop == name || prop.starts_with(&format!("{name}-"));
    [
        "font-size",
        "font",
        "outline-offset",
        "gap",
        "row-gap",
        "column-gap",
        "top",
        "right",
        "bottom",
        "left",
        "transform",
        "translate",
    ]
    .contains(&prop)
        || [
            "padding",
            "margin",
            "inset",
            "scroll-padding",
            "scroll-margin",
        ]
        .into_iter()
        .any(prefixed)
        || (prop.starts_with("border") && prop.ends_with("-radius"))
}

const LENGTH_UNITS: &[&str] = &["px", "rem", "em", "%", "ch", "ex", "vh", "vw", "lh"];

/// The first non-zero length or percentage literal in a declaration value
/// (`2px`, `-1px`, `0.6rem`, `50%`). A digit inside a name (`--sp-2`) is not
/// a literal.
fn length_literal(value: &str) -> Option<String> {
    let chars: Vec<char> = value.chars().collect();
    let starts_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '#' | '-');
    let mut i = 0;
    while i < chars.len() {
        let after_name = i > 0 && starts_name(chars[i - 1]);
        let signed = chars[i] == '-'
            && chars
                .get(i + 1)
                .is_some_and(|c| c.is_ascii_digit() || *c == '.');
        if after_name || !(chars[i].is_ascii_digit() || chars[i] == '.' || signed) {
            i += 1;
            continue;
        }
        let start = i;
        i += usize::from(signed);
        while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
            i += 1;
        }
        let number: String = chars[start..i].iter().collect();
        let unit_end = (i..chars.len())
            .find(|&j| !(chars[j].is_ascii_alphabetic() || chars[j] == '%'))
            .unwrap_or(chars.len());
        let unit: String = chars[i..unit_end].iter().collect();
        let ends_clean = chars
            .get(unit_end)
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-')));
        let nonzero = number.chars().any(|c| ('1'..='9').contains(&c));
        if nonzero && ends_clean && LENGTH_UNITS.contains(&unit.as_str()) {
            return Some(format!("{number}{unit}"));
        }
        i = unit_end.max(i + 1);
    }
    None
}

/// The token families only the two `:root` blocks may declare.
const TOKEN_FAMILIES: &[&str] = &["--fs-", "--sp-", "--r-", "--col-"];

/// What breaks the size rule in `css`: a size, space, offset or radius
/// literal in any rule but the two `:root` token blocks, and a token of a
/// size family declared outside them. Empty when the rule holds.
fn size_literals_outside_tokens(css: &str) -> Vec<String> {
    css_decls(css)
        .into_iter()
        .filter(|d| !is_dark_root(d) && !is_light_root(d))
        .filter_map(|d| {
            let where_ = d.context.join(" ");
            if TOKEN_FAMILIES.iter().any(|f| d.prop.starts_with(f)) {
                return Some(format!(
                    "{where_} {{ {}: {} }} declares a token",
                    d.prop, d.value
                ));
            }
            let literal =
                length_literal(&d.value).filter(|_| is_size_space_or_radius_prop(&d.prop))?;
            Some(format!(
                "{where_} {{ {}: {} }} has `{literal}`",
                d.prop, d.value
            ))
        })
        .collect()
}

/// No rule sets a font size, a spacing, an offset or a radius with a
/// literal, and no rule re-declares a size token: every such value is a
/// token from the `:root` blocks, so the scale is changed in one place.
/// Positive control: one rule planted after the real style is the one
/// reported.
///
/// Mutation check: set `.models-paths` `gap` back to `2px` -> red.
#[test]
fn no_size_space_or_radius_literal_outside_the_tokens() {
    let css = style();
    let planted = format!("{css}\n.size-probe {{ gap: 2px; }}");
    assert_eq!(
        size_literals_outside_tokens(&planted),
        vec![".size-probe { gap: 2px } has `2px`".to_string()],
        "positive control: the scan reads every rule of the style"
    );

    assert_eq!(size_literals_outside_tokens(&css), Vec::<String>::new());
}

#[test]
fn a_planted_size_literal_is_reported() {
    let tokens = ":root { --sp-1: 4px; --r-round: 50%; }\n\
                  @media (prefers-color-scheme: light) { :root { --sp-1: 4px; } }\n\
                  .ok { gap: var(--sp-1); padding: 0; margin: calc(-1 * var(--sp-1)); \
                        font-size: inherit; width: 3px; }";
    let cases = [
        ("a gap", ".a { gap: 3px; }", "has `3px`"),
        ("a font size", ".a { font-size: 0.7rem; }", "has `0.7rem`"),
        ("a radius", ".a { border-radius: 50%; }", "has `50%`"),
        (
            "a negative offset inside a calc",
            "@media (x) { .a { margin-bottom: calc(var(--sp-1) - 1px); } }",
            "has `1px`",
        ),
        (
            "a per-side padding",
            ".a { padding: var(--sp-1) 0.5em; }",
            "has `0.5em`",
        ),
        (
            "a size token declared in a rule",
            "@media (max-width: 640px) { :root { --fs-title: 1.35rem; } }",
            "declares a token",
        ),
        (
            "a spacing token declared in a rule",
            ".a { --sp-1: 3px; }",
            "declares a token",
        ),
        (
            "a transform offset",
            "@keyframes k { from { transform: translateY(4px); } }",
            "has `4px`",
        ),
        (
            "a translate offset",
            ".a { translate: 0 -0.25rem; }",
            "has `-0.25rem`",
        ),
        (
            "an outline offset",
            ".a:focus-visible { outline-offset: -2px; }",
            "has `-2px`",
        ),
        (
            "a literal after a string holding a comment opener",
            r#".a::before { content: "/*"; } .b { gap: 3px; }"#,
            ".b { gap: 3px } has `3px`",
        ),
        (
            "a literal after a string holding an escaped quote",
            r#".a::before { content: "\"/*"; } .b { gap: 3px; }"#,
            ".b { gap: 3px } has `3px`",
        ),
    ];
    for (label, rule, expected) in cases {
        let found = size_literals_outside_tokens(&format!("{tokens}\n{rule}"));

        assert_eq!(found.len(), 1, "{label}: {found:?}");
        assert!(found[0].ends_with(expected), "{label}: {found:?}");
    }
}

/// The four type steps, in px at the default 16px text size.
const TYPE_SCALE_PX: &[(&str, f64)] = &[
    ("--fs-small", 12.5),
    ("--fs-base", 15.0),
    ("--fs-section", 18.0),
    ("--fs-title", 26.0),
];

/// The page has four text sizes and no others: exactly four `--fs-*` tokens,
/// each declared once in the top-level `:root`, at 12.5, 15, 18 and 26 px in
/// both themes; the body reads at the base step; every font size a rule
/// sets is one of them or `inherit`. Positive control: the font-size scan
/// reads more than a handful of rules.
///
/// Mutation check: add a fifth `--fs-` token to `:root` -> red.
#[test]
fn the_type_scale_is_four_tokens_at_12_5_15_18_26_px() {
    let css = style();
    let decls = css_decls(&css);
    let declared: Vec<String> = decls
        .iter()
        .filter(|d| d.prop.starts_with("--fs-"))
        .map(|d| format!("{} in {:?}", d.prop, d.context))
        .collect();
    let expected: Vec<String> = TYPE_SCALE_PX
        .iter()
        .map(|(name, _)| format!("{name} in [\":root\"]"))
        .collect();
    assert_eq!(declared, expected);

    for light in [false, true] {
        for (name, px) in TYPE_SCALE_PX {
            let probe = format!("{css}\n.scale-probe {{ font-size: var({name}); }}");

            assert_eq!(
                font_size_px(&probe, ".scale-probe", light),
                *px,
                "{name} (light: {light})"
            );
        }
        assert_eq!(
            font_size_px(&css, "body", light),
            15.0,
            "body (light: {light})"
        );
    }

    let allowed: Vec<String> = TYPE_SCALE_PX
        .iter()
        .map(|(name, _)| format!("var({name})"))
        .chain(["inherit".to_string()])
        .collect();
    let sizes: Vec<&Decl> = decls.iter().filter(|d| d.prop == "font-size").collect();
    assert!(
        sizes.len() > 50,
        "positive control: {} font sizes read",
        sizes.len()
    );
    let off_scale: Vec<String> = sizes
        .iter()
        .filter(|d| !allowed.contains(&d.value))
        .map(|d| format!("{:?} font-size: {}", d.context, d.value))
        .collect();
    assert_eq!(off_scale, Vec::<String>::new());
}

/// The durations an animation or a transition names come from the motion
/// tokens: no rule carries a literal time. Positive control: the planted
/// literal in each form is reported.
#[test]
fn no_animation_or_transition_carries_a_literal_duration() {
    let literal_times = |css: &str| -> Vec<String> {
        css_decls(css)
            .into_iter()
            .filter(|d| d.prop.starts_with("animation") || d.prop.starts_with("transition"))
            .filter(|d| {
                d.value.split([' ', ',', '(', ')']).any(|word| {
                    let digits = word.strip_suffix("ms").or_else(|| word.strip_suffix('s'));
                    digits.is_some_and(|n| !n.is_empty() && n.parse::<f64>().is_ok())
                })
            })
            .map(|d| format!("{}: {}", d.prop, d.value))
            .collect()
    };
    for planted in [
        ".a { animation: k 220ms var(--ease) both; }",
        ".a { transition: opacity var(--dur), width 1.5s; }",
        ".a { animation-duration: 2s; }",
    ] {
        assert_eq!(literal_times(planted).len(), 1, "{planted}");
    }

    assert_eq!(literal_times(&style()), Vec::<String>::new());
}

#[test]
fn reduced_motion_turns_the_change_highlight_off() {
    let decls = css_decls(&style());
    let reduced = "@media (prefers-reduced-motion: reduce)";
    let selectors: Vec<&str> = decls
        .iter()
        .filter(|d| d.context.len() == 2 && d.context[0] == reduced && d.prop == "animation")
        .filter(|d| d.value == "none")
        .map(|d| d.context[1].as_str())
        .collect();

    assert!(
        selectors
            .iter()
            .any(|s| s.split(',').any(|sel| sel.trim() == ".changed")),
        "the reduced-motion block sets `.changed` to `animation: none`; it covers {selectors:?}"
    );
}

#[test]
fn series_colors_are_distinct_and_keep_clear_of_the_state_hues() {
    let css = style();
    for light in [false, true] {
        let tokens = theme_tokens(&css, light);
        let states: Vec<f64> = ["--ok", "--warn", "--neg"]
            .iter()
            .map(|s| hue_of(&tokens, s))
            .collect();
        let values: Vec<&str> = series_names().iter().map(|n| resolve(&tokens, n)).collect();
        for (i, name) in series_names().iter().enumerate() {
            let hue = hue_of(&tokens, name);
            for state in &states {
                assert!(
                    hue_distance(hue, *state) >= 40.0,
                    "{name} hue {hue} within 40 degrees of a state hue {state} (light: {light})"
                );
            }
            assert!(
                !values[..i].contains(&values[i]),
                "{name} repeats an earlier series (light: {light})"
            );
        }
    }
}

#[test]
fn series_colors_keep_three_to_one_against_the_surface() {
    let css = style();
    for light in [false, true] {
        let tokens = theme_tokens(&css, light);
        let surface = srgba(resolve(&tokens, "--surface"));
        for name in series_names() {
            let ratio = contrast(srgba(resolve(&tokens, &name)), surface);
            assert!(
                ratio >= 3.0,
                "{name} on --surface is {ratio:.2}:1 (light: {light})"
            );
        }
    }
}

#[test]
fn the_active_group_by_button_text_keeps_four_and_a_half_to_one() {
    let css = style();
    let decls = css_decls(&css);
    assert_eq!(
        block(&decls, "", ".gbbtn--on"),
        vec![
            ("background", "var(--accent-soft)"),
            ("color", "var(--accent-ink)")
        ]
    );
    for light in [false, true] {
        let tokens = theme_tokens(&css, light);
        for page in ["--surface", "--bg"] {
            let base = srgba(resolve(&tokens, page));
            let fill = over(srgba(resolve(&tokens, "--accent-soft")), base);
            let ratio = contrast(srgba(resolve(&tokens, "--accent-ink")), fill);
            assert!(ratio >= 4.5, "on {page}: {ratio:.2}:1 (light: {light})");
        }
    }
}

/// A lane retrying its breaker reads degraded, as a rate limit does, and its
/// pill text keeps 4.5:1 on its fill over every reading background in both
/// themes.
#[test]
fn the_retrying_state_pill_is_degraded_and_keeps_four_and_a_half_to_one() {
    let css = style();
    let rule = decls_naming(&css, ".elig-breaker_retrying");
    assert_eq!(
        rule.iter()
            .map(|(_, prop, value)| (prop.as_str(), value.as_str()))
            .collect::<Vec<_>>(),
        [
            ("background", "var(--pill-warn-bg)"),
            ("color", "var(--pill-warn-fg)")
        ]
    );
    for light in [false, true] {
        let tokens = theme_tokens(&css, light);
        for page in ["--surface", "--bg"] {
            let base = srgba(resolve(&tokens, page));
            let fill = over(srgba(resolve(&tokens, "--pill-warn-bg")), base);
            let ratio = contrast(srgba(resolve(&tokens, "--pill-warn-fg")), fill);
            assert!(ratio >= 4.5, "on {page}: {ratio:.2}:1 (light: {light})");
        }
    }
}

/// The pressed range button is marked by more than its fill: accent text
/// and an underline, as the pressed Group by button is, so a hovered button
/// (a fill alone) never reads as a second selection. The text keeps 4.5:1 on
/// its fill in both themes.
///
/// Mutation check: set the pressed rule back to `background:
/// var(--surface-2); color: var(--fg);` -> red.
#[test]
fn the_pressed_range_button_is_marked_by_text_and_underline() {
    let css = style();
    let decls = css_decls(&css);
    let pressed = block(&decls, "", ".windowsel button[aria-pressed=\"true\"]");
    let hover = block(&decls, "", ".windowsel button:hover");
    let value = |rules: &[(&str, &str)], prop: &str| {
        rules
            .iter()
            .rfind(|(p, _)| *p == prop)
            .map(|(_, v)| (*v).to_owned())
    };
    assert_eq!(
        value(&pressed, "color").as_deref(),
        Some("var(--accent-ink)")
    );
    assert!(
        value(&pressed, "box-shadow").is_some_and(|v| v.contains("var(--accent)")),
        "{pressed:?}"
    );
    assert_ne!(value(&pressed, "color"), value(&hover, "color"));
    assert!(value(&hover, "box-shadow").is_none(), "{hover:?}");
    for light in [false, true] {
        let tokens = theme_tokens(&css, light);
        let base = srgba(resolve(&tokens, "--surface"));
        let fill = over(srgba(resolve(&tokens, "--accent-soft")), base);
        let ratio = contrast(srgba(resolve(&tokens, "--accent-ink")), fill);
        assert!(ratio >= 4.5, "{ratio:.2}:1 (light: {light})");
    }
}

/// Faint text on a selected provider card (the accent tint over the page,
/// a card or the raised surface) keeps 4.5:1 in both themes.
///
/// Mutation check: set the light `--faint` back to `#646e79` -> red (4.33:1
/// on the tint over --bg).
#[test]
fn faint_text_on_a_selected_card_keeps_four_and_a_half_to_one() {
    let css = style();
    let decls = css_decls(&css);
    assert!(
        block(&decls, "", ".provcard--on").contains(&("background", "var(--accent-soft)")),
        "the selected card is tinted with --accent-soft"
    );
    for light in [false, true] {
        let tokens = theme_tokens(&css, light);
        let faint = srgba(resolve(&tokens, "--faint"));
        let tint = srgba(resolve(&tokens, "--accent-soft"));
        for bg in TEXT_BACKGROUNDS {
            let fill = over(tint, srgba(resolve(&tokens, bg)));
            let ratio = contrast(faint, fill);
            assert!(
                ratio >= 4.5,
                "on the tint over {bg}: {ratio:.2}:1 (light: {light})"
            );
        }
    }
}

#[test]
fn the_contrast_formula_matches_the_wcag_reference_points() {
    let black = srgba("#000000");
    let white = srgba("#ffffff");

    assert!((contrast(black, white) - 21.0).abs() < 1e-9);
    assert!((contrast(srgba("#767676"), white) - 4.54).abs() < 0.01);
    assert!((relative_luminance(srgba("oklch(1 0 0)")) - 1.0).abs() < 1e-3);
}

/// The classes that mark a reading or a verdict as old: the stale meters
/// and traffic figures, the last known verdict kept through an outage and a
/// tab badge whose source is not current. Text inside them is dimmed by
/// color, never by opacity; an opacity is allowed only on a mark (a meter
/// fill, the verdict dot).
const STALE_READING_CLASSES: &[&str] = &[
    ".meter--stale",
    ".acct-traffic--stale",
    ".verdict--stale",
    ".tab-badge--dimmed",
];

/// The backgrounds a reading's text is drawn on.
const TEXT_BACKGROUNDS: &[&str] = &["--bg", "--surface", "--surface-2"];

/// A tab badge's tone and the pill background it draws its text on. The
/// pill is translucent and the tab bar under it is `--surface`.
const BADGE_PILLS: &[(&str, &str)] = &[
    (".tab-badge--warn", "--pill-warn-bg"),
    (".tab-badge--error", "--pill-err-bg"),
    (".tab-badge--muted", "--pill-neutral-bg"),
];

/// Every `(selector, prop, value)` declared at top level whose selector names
/// `class`, one entry per selector of a selector list.
fn decls_naming(css: &str, class: &str) -> Vec<(String, String, String)> {
    css_decls(css)
        .into_iter()
        .filter(|d| d.context.len() == 1)
        .flat_map(|d| {
            d.context[0]
                .split(',')
                .map(str::trim)
                .filter(|sel| {
                    sel.split(|c: char| c.is_whitespace() || c == '>')
                        .any(|part| part == class || part.starts_with(&format!("{class}.")))
                })
                .map(|sel| (sel.to_string(), d.prop.clone(), d.value.clone()))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The opaque backgrounds the text `sel` colors is drawn on in one theme:
/// its pill over the tab bar for a badge of a known tone, else every reading
/// background.
fn text_backgrounds(sel: &str, tokens: &BTreeMap<String, String>) -> Vec<(String, [f64; 4])> {
    if let Some((_, pill)) = BADGE_PILLS.iter().find(|(tone, _)| sel.contains(tone)) {
        let bar = srgba(resolve(tokens, "--surface"));
        return vec![(
            format!("{pill} over --surface"),
            over(srgba(resolve(tokens, pill)), bar),
        )];
    }
    TEXT_BACKGROUNDS
        .iter()
        .map(|bg| ((*bg).to_string(), srgba(resolve(tokens, bg))))
        .collect()
}

/// What breaks the stale-reading text rule in `css`: an opacity on anything
/// but a mark, or a text color under 4.5:1 on its background in either
/// theme. Empty when the rule holds.
fn stale_text_faults(css: &str) -> Vec<String> {
    let mut faults = Vec::new();
    for class in STALE_READING_CLASSES {
        for (sel, prop, value) in decls_naming(css, class) {
            if prop == "opacity" && !sel.ends_with("-fill") && !sel.ends_with("-dot") {
                faults.push(format!("{sel} dims text with opacity {value}"));
            }
            if prop != "color" {
                continue;
            }
            let token = value
                .strip_prefix("var(")
                .and_then(|v| v.strip_suffix(')'))
                .unwrap_or_else(|| panic!("{sel}: color `{value}` is not a token"));
            for light in [false, true] {
                let tokens = theme_tokens(css, light);
                let text = srgba(resolve(&tokens, token));
                for (bg, behind) in text_backgrounds(&sel, &tokens) {
                    let ratio = contrast(text, behind);
                    if ratio < 4.5 {
                        faults.push(format!("{sel} on {bg} is {ratio:.2}:1 (light: {light})"));
                    }
                }
            }
        }
    }
    faults
}

/// Old text keeps 4.5:1 in both themes: no rule dims a stale reading, the
/// verdict kept through an outage or a dimmed tab badge with opacity, and
/// every color a stale rule gives text passes on its background (a badge on
/// its own pill). Positive control: each stale class recolors some text,
/// and both badge tones that carry a number are recolored when dimmed.
///
/// Mutation checks: restore `.meter--stale { opacity: 0.6; }` -> red;
/// restore `.verdict--stale .verdict-text { opacity: 0.55; }` -> red;
/// restore `.tab-badge--dimmed { opacity: 0.55; }` -> red.
#[test]
fn stale_reading_text_keeps_four_and_a_half_to_one_in_both_themes() {
    let css = style();
    for class in STALE_READING_CLASSES {
        assert!(
            decls_naming(&css, class)
                .iter()
                .any(|(_, prop, _)| prop == "color"),
            "{class} recolors no text; the scan is not seeing it"
        );
    }
    let badge_colors = decls_naming(&css, ".tab-badge--dimmed");
    for tone in [".tab-badge--warn", ".tab-badge--error"] {
        assert!(
            badge_colors
                .iter()
                .any(|(sel, prop, _)| prop == "color" && sel.contains(tone)),
            "a dimmed {tone} badge keeps its full-strength text"
        );
    }

    assert_eq!(stale_text_faults(&css), Vec::<String>::new());
}

#[test]
fn the_stale_text_scan_reports_opacity_and_a_low_contrast_color() {
    let css = style();
    let dimmed = format!("{css}\n.meter--stale {{ opacity: 0.6; }}\n");
    let faded_verdict = format!("{css}\n.verdict--stale .verdict-text {{ opacity: 0.55; }}\n");
    let faded_badge = format!("{css}\n.tab-badge--dimmed {{ opacity: 0.55; }}\n");
    let faint_fill = format!("{css}\n.meter--stale .meter-fill {{ opacity: 0.5; }}\n");
    let low = format!("{css}\n.acct-traffic--stale .x {{ color: var(--border-strong); }}\n");
    let low_badge =
        format!("{css}\n.tab-badge--dimmed.tab-badge--warn {{ color: var(--border-strong); }}\n");

    assert_eq!(
        stale_text_faults(&dimmed),
        vec![".meter--stale dims text with opacity 0.6"]
    );
    assert_eq!(
        stale_text_faults(&faded_verdict),
        vec![".verdict--stale .verdict-text dims text with opacity 0.55"]
    );
    assert_eq!(
        stale_text_faults(&faded_badge),
        vec![".tab-badge--dimmed dims text with opacity 0.55"]
    );
    assert!(stale_text_faults(&faint_fill).is_empty());
    assert!(
        stale_text_faults(&low)
            .iter()
            .any(|f| f.starts_with(".acct-traffic--stale .x on --bg")),
        "{:?}",
        stale_text_faults(&low)
    );
    assert_eq!(
        stale_text_faults(&low_badge),
        vec![
            ".tab-badge--dimmed.tab-badge--warn on --pill-warn-bg over --surface is 1.16:1 \
             (light: false)",
            ".tab-badge--dimmed.tab-badge--warn on --pill-warn-bg over --surface is 1.35:1 \
             (light: true)"
        ]
    );
}

fn stale_mark_opacity(tokens: &BTreeMap<String, String>) -> f64 {
    resolve(tokens, "--stale-mark-opacity")
        .parse()
        .expect("the stale mark opacity is a number")
}

/// A stale meter's fill is dimmed, and at that opacity every meter color
/// keeps 3:1 against its track and against the card, in both themes.
///
/// Mutation check: set the dark `--stale-mark-opacity` to 0.6 -> red
/// (`--meter-full` dimmed on `--border` is 2.80:1).
#[test]
fn a_dimmed_stale_meter_fill_keeps_three_to_one() {
    let css = style();
    for light in [false, true] {
        let tokens = theme_tokens(&css, light);
        let alpha = stale_mark_opacity(&tokens);
        assert!(alpha < 1.0, "the stale fill is dimmed");
        for meter in ["--meter", "--meter-warn", "--meter-full"] {
            let [r, g, b, _] = srgba(resolve(&tokens, meter));
            for behind in ["--border", "--surface"] {
                let base = srgba(resolve(&tokens, behind));
                let fill = over([r, g, b, alpha], base);
                let ratio = contrast(fill, base);
                assert!(
                    ratio >= 3.0,
                    "{meter} dimmed on {behind} is {ratio:.2}:1 (light: {light})"
                );
            }
        }
    }
}

/// The dark theme dims a stale meter fill further than the light theme,
/// whose 0.85 sits close to its 3:1 floor: with the light value at 0.83,
/// `a_dimmed_stale_meter_fill_keeps_three_to_one` fails (`--meter` dimmed
/// on `--border` is 2.97:1); at 0.84 it passes.
///
/// Mutation checks: drop the light block's `--stale-mark-opacity` -> red
/// (light follows the dark 0.65); set the dark value back to 0.85 -> red.
#[test]
fn the_dark_theme_dims_a_stale_meter_fill_further_than_light() {
    let css = style();
    let (dark, light) = (
        stale_mark_opacity(&theme_tokens(&css, false)),
        stale_mark_opacity(&theme_tokens(&css, true)),
    );

    assert!((light - 0.85).abs() < 1e-9, "light is {light}");
    assert!(dark < light, "dark {dark} is not dimmer than light {light}");
}

/// The Now "see Accounts" link, the shared "see <view>" link (Doctor's
/// "see Models") and the Models nickname link keep 4.5:1 on the page and on
/// a card in both themes, and the shared link draws the accent focus ring.
///
/// Mutation checks: color `.glance-link` with `var(--accent)` -> red (light
/// on --bg is 4.43:1); drop the `.view-link` color -> red (no color); color
/// `.models-link` with `var(--accent)` -> red.
#[test]
fn the_see_view_and_nickname_links_keep_four_and_a_half_to_one() {
    let css = style();
    let decls = css_decls(&css);
    for sel in [".glance-link", ".view-link", ".models-link"] {
        let (_, value) = block(&decls, "", sel)
            .into_iter()
            .rfind(|(prop, _)| *prop == "color")
            .unwrap_or_else(|| panic!("{sel} declares a color"));
        let token = value
            .strip_prefix("var(")
            .and_then(|v| v.strip_suffix(')'))
            .expect("the link color is a token");
        for light in [false, true] {
            let tokens = theme_tokens(&css, light);
            for bg in TEXT_BACKGROUNDS {
                let ratio = contrast(srgba(resolve(&tokens, token)), srgba(resolve(&tokens, bg)));
                assert!(ratio >= 4.5, "{sel} on {bg}: {ratio:.2}:1 (light: {light})");
            }
        }
    }
    assert_eq!(
        block(&decls, "", ".view-link:focus-visible"),
        vec![
            ("outline", "2px solid var(--accent)"),
            ("outline-offset", "var(--sp-half)")
        ]
    );
}

/// A click selects a whole value only on a command the operator runs as
/// is: the Now and Accounts fixes, the Models cause fix and a command a
/// Doctor remediation quotes. A raw
/// token or an inline value stays selectable in part (Ctrl+A on it when
/// focused still takes all of it). Positive control: the fix commands are
/// found, so the scan sees `user-select` declarations.
///
/// Mutation check: add `user-select: all;` to `.attn-raw-code` -> red.
#[test]
fn only_fix_commands_select_whole_on_click() {
    let css = style();
    let mut whole: Vec<String> = css_decls(&css)
        .into_iter()
        .filter(|d| d.prop == "user-select" && d.value == "all")
        .flat_map(|d| {
            d.context.last().map_or_else(Vec::new, |sel| {
                sel.split(',').map(|s| s.trim().to_string()).collect()
            })
        })
        .collect();
    whole.sort();

    assert_eq!(
        whole,
        vec![
            ".acct-fix-code",
            ".attn-fix-code",
            ".docfix-code",
            ".models-cause-fix"
        ]
    );
}

/// The class of every copyable code element the script builds, read from
/// its `copyableCode('<class>', ...)` calls, sorted and deduplicated.
fn copyable_code_classes(script: &str) -> Vec<String> {
    let mut classes: Vec<String> = script
        .split("copyableCode('")
        .skip(1)
        .filter_map(|rest| rest.split_once('\'').map(|(class, _)| class.to_string()))
        .collect();
    classes.sort();
    classes.dedup();
    classes
}

/// The copyable classes in `script` whose top-level rules in `css` do not
/// keep a run of spaces as written.
fn copyable_classes_collapsing_spaces(script: &str, css: &str) -> Vec<String> {
    let decls = css_decls(css);
    copyable_code_classes(script)
        .into_iter()
        .filter(|class| {
            let selector = format!(".{class}");
            !decls.iter().any(|d| {
                d.context.len() == 1
                    && d.context[0] == selector
                    && d.prop == "white-space"
                    && matches!(d.value.as_str(), "pre" | "pre-wrap" | "break-spaces")
            })
        })
        .collect()
}

/// Every copyable code element shows and copies its text exactly: each class
/// the script hands `copyableCode` keeps a run of spaces. Positive controls:
/// the scan finds the fix and base URL classes, and a planted copyable class
/// with no such rule is the one reported.
///
/// Mutation checks: drop `white-space: pre-wrap` from `.models-cause-fix`
/// -> red; drop it from `.code-inline` -> red.
#[test]
fn every_copyable_code_class_keeps_its_spaces() {
    let css = style();
    let js = script();
    let classes = copyable_code_classes(&js);
    for expected in [
        "acct-fix-code",
        "attn-fix-code",
        "code-inline",
        "docfix-code",
        "models-cause-fix",
    ] {
        assert!(
            classes.iter().any(|c| c == expected),
            "positive control: {expected} in {classes:?}"
        );
    }
    let planted = format!("{js}\ncopyableCode('planted-code', 'a  b');");
    assert_eq!(
        copyable_classes_collapsing_spaces(&planted, &css),
        vec!["planted-code".to_string()],
        "positive control: an unstyled copyable class is reported"
    );

    assert_eq!(
        copyable_classes_collapsing_spaces(&js, &css),
        Vec::<String>::new()
    );
}

/// A Doctor remediation reads as prose in the UI face with no box of its
/// own; only the commands it quotes are code, each in the chip the
/// attention fix uses (its surface, border and radius).
///
/// Mutation checks: set `.docfix-text` back to `var(--font-mono)` -> red;
/// drop the `.docfix-code` border -> red.
#[test]
fn a_remediation_is_prose_with_only_its_commands_as_code_chips() {
    let css = style();
    let decls = css_decls(&css);
    let value = |sel: &str, prop: &str| {
        block(&decls, "", sel)
            .into_iter()
            .rfind(|(p, _)| *p == prop)
            .map(|(_, v)| v.to_owned())
    };

    assert_eq!(
        value(".docfix-text", "font-family").as_deref(),
        Some("var(--font-ui)")
    );
    for prop in ["background", "border", "padding"] {
        assert_eq!(value(".docfix-text", prop), None, ".docfix-text {prop}");
    }
    assert_eq!(
        value(".docfix-code", "font-family").as_deref(),
        Some("var(--font-mono)")
    );
    for prop in ["background", "border", "border-radius"] {
        assert!(
            value(".attn-fix-code", prop).is_some(),
            "positive control: the attention chip declares {prop}"
        );
        assert_eq!(
            value(".docfix-code", prop),
            value(".attn-fix-code", prop),
            ".docfix-code {prop}"
        );
    }
}

/// A recovered attention line is drawn in the faint token on a transparent
/// fill, and every part of it inherits that color, so the line keeps 4.5:1
/// on any surface its section sits on, in both themes.
///
/// Mutation checks: color `.attn-item--recovered` with `var(--border)` ->
/// red (under 4.5:1); give `.attn-item--recovered .attn-cause` its own
/// color -> red.
#[test]
fn a_recovered_attention_line_keeps_four_and_a_half_to_one() {
    let css = style();
    let decls = css_decls(&css);
    let line = block(&decls, "", ".attn-item--recovered");
    let color = |decls: &[(&str, &str)]| {
        decls
            .iter()
            .rfind(|(prop, _)| *prop == "color")
            .map(|(_, v)| v.to_string())
    };
    assert!(
        line.contains(&("background", "transparent")),
        "the line has no fill of its own: {line:?}"
    );
    let value = color(&line).expect("the recovered line declares a color");
    let token = value
        .strip_prefix("var(")
        .and_then(|v| v.strip_suffix(')'))
        .expect("the line color is a token");
    for part in [
        ".attn-item--recovered .attn-subject",
        ".attn-item--recovered .attn-cause",
        ".attn-item--recovered .attn-recovered",
    ] {
        assert_eq!(
            color(&block(&decls, "", part)).as_deref(),
            Some("inherit"),
            "{part} keeps the line's color"
        );
    }
    for light in [false, true] {
        let tokens = theme_tokens(&css, light);
        for bg in TEXT_BACKGROUNDS {
            let ratio = contrast(srgba(resolve(&tokens, token)), srgba(resolve(&tokens, bg)));
            assert!(ratio >= 4.5, "on {bg}: {ratio:.2}:1 (light: {light})");
        }
    }
}

/// The token a `color` or `background` declaration of `selector` names.
fn declared_token(decls: &[Decl], selector: &str, prop: &str) -> String {
    let (_, value) = block(decls, "", selector)
        .into_iter()
        .rfind(|(p, _)| *p == prop)
        .unwrap_or_else(|| panic!("{selector} declares {prop}"));
    value
        .strip_prefix("var(")
        .and_then(|v| v.strip_suffix(')'))
        .unwrap_or_else(|| panic!("{selector} {prop} is a token: {value}"))
        .to_string()
}

/// The detail panel's keys, block labels and values keep 4.5:1 against the
/// opened row's own surface, in both themes. Positive control: the panel
/// rules and the opened row's background are found.
///
/// Mutation check: paint `.deflist dt, .dpanel-label` with
/// `var(--border-strong)` -> red.
#[test]
fn detail_panel_text_keeps_four_and_a_half_to_one_on_the_opened_row() {
    let css = style();
    let decls = css_decls(&css);
    let surface = declared_token(&decls, ".detail-row > td", "background");
    for sel in [".deflist dt, .dpanel-label", ".deflist dd"] {
        let token = declared_token(&decls, sel, "color");
        for light in [false, true] {
            let tokens = theme_tokens(&css, light);
            let ratio = contrast(
                srgba(resolve(&tokens, &token)),
                srgba(resolve(&tokens, &surface)),
            );
            assert!(
                ratio >= 4.5,
                "{sel} on {surface}: {ratio:.2}:1 (light: {light})"
            );
        }
    }
}

/// The API-price star and the faint dash of a cost with nothing priced keep
/// 4.5:1 in both themes, on every surface a cost figure sits on: the page,
/// a card, the raised surface, and the accent tint of a selected provider
/// card over each. Positive control: both rules are found and name tokens.
///
/// Mutation checks: paint `.cost-star` with `var(--border-strong)` -> red;
/// paint `.mag-zero` with `var(--border)` -> red.
#[test]
fn the_cost_star_and_the_empty_cost_dash_keep_four_and_a_half_to_one() {
    let css = style();
    let decls = css_decls(&css);
    for sel in [".cost-star", ".mag-zero"] {
        let token = declared_token(&decls, sel, "color");
        for light in [false, true] {
            let tokens = theme_tokens(&css, light);
            let text = srgba(resolve(&tokens, &token));
            let tint = srgba(resolve(&tokens, "--accent-soft"));
            for bg in TEXT_BACKGROUNDS {
                let base = srgba(resolve(&tokens, bg));
                for (on, fill) in [("plain", base), ("selected card", over(tint, base))] {
                    let ratio = contrast(text, fill);
                    assert!(
                        ratio >= 4.5,
                        "{sel} on {bg} ({on}): {ratio:.2}:1 (light: {light})"
                    );
                }
            }
        }
    }
}

/// A disclosure's summary line (Config's resolved cells, Doctor's passes)
/// keeps 4.5:1 on the page and on a card in both themes: the shared
/// `details > summary` rule and any rule that recolors a summary after it.
/// Positive control: the shared rule is among the summary colors read.
///
/// Mutation check: paint `details > summary` with `var(--accent)` again ->
/// red (light on --bg is under 4.5:1).
#[test]
fn a_disclosure_summary_keeps_four_and_a_half_to_one_in_both_themes() {
    let css = style();
    let decls = css_decls(&css);
    let painted: Vec<(&str, &str)> = decls
        .iter()
        .filter(|d| d.prop == "color")
        .filter_map(|d| {
            let sel = d.context.last()?;
            sel.contains("summary")
                .then_some((sel.as_str(), d.value.as_str()))
        })
        .collect();
    assert!(
        painted.iter().any(|(sel, _)| *sel == "details > summary"),
        "the shared summary rule paints a color: {painted:?}"
    );
    for (sel, value) in painted {
        let token = value
            .strip_prefix("var(")
            .and_then(|v| v.strip_suffix(')'))
            .unwrap_or_else(|| panic!("{sel} color is a token: {value}"));
        for light in [false, true] {
            let tokens = theme_tokens(&css, light);
            for bg in ["--bg", "--surface"] {
                let ratio = contrast(srgba(resolve(&tokens, token)), srgba(resolve(&tokens, bg)));
                assert!(ratio >= 4.5, "{sel} on {bg}: {ratio:.2}:1 (light: {light})");
            }
        }
    }
}

/// The selectors allowed the monospace face: what a reader copies (code,
/// commands, model ids, paths, config keys, a name the operator typed into
/// the config wherever it is drawn, and the cells of the table columns
/// keyed by an identifier: model, alias, provider, pool and capability
/// target names).
const MONOSPACE_SELECTORS: &[&str] = &[
    ".acct-fix-code",
    ".acct-place-key",
    ".attn-fix-code",
    ".cfg-name",
    ".cfgfact--path .cfgfact-value",
    ".cfgpool-entry",
    ".code-inline",
    ".docfix-code",
    ".models-cause-fix",
    ".models-path-name",
    ".models-upstream",
    ".problem-kind",
    ".report-copy-code",
    ".report-text",
    ".traffic-key",
    ".traffic-stepname",
    ".unavailable-code",
    ".row-ident",
];

/// Every selector in `css` that sets the monospace face and is not in the
/// allow-list, one entry per selector of a selector list.
fn monospace_outside_identifiers(css: &str) -> Vec<String> {
    css_decls(css)
        .into_iter()
        .filter(|d| d.value.contains("var(--font-mono)") && !d.prop.starts_with("--"))
        .flat_map(|d| {
            d.context.last().map_or_else(Vec::new, |sel| {
                sel.split(',').map(|s| s.trim().to_string()).collect()
            })
        })
        .filter(|sel| !MONOSPACE_SELECTORS.contains(&sel.as_str()))
        .collect()
}

/// Monospace is only on the selectors a reader copies from; figures,
/// labels and prose are in the UI sans. Positive control: a figure selector
/// planted after the real style is the one reported, and every allowed
/// selector is really declared.
///
/// Mutation check: set `.meter-pct` back to `var(--font-mono)` -> red.
#[test]
fn monospace_is_only_on_identifier_selectors() {
    let css = style();
    let planted = format!("{css}\n.planted-figure {{ font-family: var(--font-mono); }}");
    assert_eq!(
        monospace_outside_identifiers(&planted),
        vec![".planted-figure".to_string()],
        "positive control: the scan reads every rule of the style"
    );
    let decls = css_decls(&css);
    for sel in MONOSPACE_SELECTORS {
        assert_eq!(
            block(&decls, "", sel)
                .into_iter()
                .rfind(|(p, _)| *p == "font-family")
                .map(|(_, v)| v),
            Some("var(--font-mono)"),
            "{sel} is allowed monospace but does not set it"
        );
    }

    assert_eq!(monospace_outside_identifiers(&css), Vec::<String>::new());
}

/// The figure cells, the meter percent, the Now tile figure and the Doctor
/// count read in the UI sans with tabular figures, so columns of numbers
/// align without the monospace face.
///
/// Mutation checks: set `.kpi-value` back to `var(--font-mono)` -> red;
/// drop `font-variant-numeric` from `.doccount-value` -> red.
#[test]
fn figures_use_tabular_sans() {
    let css = style();
    let decls = css_decls(&css);
    let value = |sel: &str, prop: &str| {
        block(&decls, "", sel)
            .into_iter()
            .rfind(|(p, _)| *p == prop)
            .map(|(_, v)| v.to_owned())
    };
    for sel in [
        "th.num, td.num",
        ".meter-pct",
        ".kpi-value",
        ".doccount-value",
    ] {
        assert_eq!(
            value(sel, "font-family").as_deref(),
            Some("var(--font-ui)"),
            "{sel}"
        );
        assert_eq!(
            value(sel, "font-variant-numeric").as_deref(),
            Some("tabular-nums"),
            "{sel}"
        );
    }
}

/// Every rule that sets text in capitals or spaces its letters apart, as
/// `selector { prop: value }`.
fn capital_or_spaced_labels(css: &str) -> Vec<String> {
    css_decls(css)
        .into_iter()
        .filter(|d| {
            (d.prop == "text-transform" && d.value == "uppercase")
                || (d.prop == "letter-spacing"
                    && d.value.parse::<f64>().is_err()
                    && !d.value.starts_with('-')
                    && d.value.chars().any(|c| c.is_ascii_digit() && c != '0'))
        })
        .map(|d| format!("{} {{ {}: {} }}", d.context.join(" "), d.prop, d.value))
        .collect()
}

/// Labels are written in sentence case and drawn as written: no rule sets
/// text in capitals or spaces letters apart (a tightening negative spacing
/// is allowed). Positive control: both planted rules are reported.
///
/// Mutation check: put `text-transform: uppercase` back on `.kpi-label` ->
/// red.
#[test]
fn no_label_is_set_in_capitals_or_letter_spaced() {
    let css = style();
    let planted = format!(
        "{css}\n.probe-a {{ text-transform: uppercase; }}\n.probe-b {{ letter-spacing: 0.07em; }}"
    );
    assert_eq!(
        capital_or_spaced_labels(&planted),
        vec![
            ".probe-a { text-transform: uppercase }".to_string(),
            ".probe-b { letter-spacing: 0.07em }".to_string()
        ],
        "positive control: the scan reads every rule of the style"
    );

    assert_eq!(capital_or_spaced_labels(&css), Vec::<String>::new());
}

/// A section's title reads one step above the text, in the title weight,
/// and a table's column heads read small, muted and in a medium weight, so
/// heads stay quieter than the rows they label.
///
/// Mutation checks: set `.card-title` back to `var(--fs-base)` -> red; set
/// `thead th` back to `font-weight: 600` -> red.
#[test]
fn section_titles_and_table_heads_sit_on_the_scale() {
    let css = style();
    let decls = css_decls(&css);
    let value = |sel: &str, prop: &str| {
        block(&decls, "", sel)
            .into_iter()
            .rfind(|(p, _)| *p == prop)
            .map(|(_, v)| v.to_owned())
    };
    let cases = [
        (".card-title", "font-size", "var(--fs-section)"),
        (".card-title", "font-weight", "600"),
        ("thead th", "font-size", "var(--fs-small)"),
        ("thead th", "font-weight", "500"),
        ("thead th", "color", "var(--faint)"),
        ("tbody th, tbody td", "height", "var(--row-min)"),
    ];
    for (sel, prop, expected) in cases {
        assert_eq!(value(sel, prop).as_deref(), Some(expected), "{sel} {prop}");
    }
}

/// The rules whose font size is the view-title step, as their selectors.
fn title_size_selectors(css: &str) -> Vec<String> {
    css_decls(css)
        .into_iter()
        .filter(|d| d.prop == "font-size" && d.value == "var(--fs-title)")
        .map(|d| d.context.join(" "))
        .collect()
}

/// Now spends its emphasis in one place: the tile figures are the only text
/// at the view-title step, and every other figure on Now (the provider cost,
/// the split-tile halves) sits one step below it, in the value weight.
/// Positive control: a planted second rule at the title step is reported.
///
/// Mutation checks: set `.provcard-cost` to `var(--fs-title)` -> red; put
/// `font-weight: 600` back on `.kpi-halfvalue` -> red.
#[test]
fn now_has_one_figure_at_the_title_step() {
    let css = style();
    let planted = format!("{css}\n.title-probe {{ font-size: var(--fs-title); }}");
    assert_eq!(
        title_size_selectors(&planted),
        vec![".kpi-value".to_string(), ".title-probe".to_string()],
        "positive control: the scan reads every rule of the style"
    );

    assert_eq!(title_size_selectors(&css), vec![".kpi-value".to_string()]);
    let decls = css_decls(&css);
    for sel in [".provcard-cost", ".kpi-halfvalue"] {
        let rule = block(&decls, "", sel);
        assert!(
            rule.contains(&("font-size", "var(--fs-section)")),
            "{sel}: {rule:?}"
        );
        assert!(
            !rule.iter().any(|(p, _)| *p == "font-weight"),
            "{sel} sets its own weight: {rule:?}"
        );
    }
}
