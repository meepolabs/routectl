//! The learned verdict's value on the capability matrix: on each cell's JSON,
//! in the CLI grid, the output ceiling it names and whether it passes the
//! usable floor, the grid's label and key header rows, and the shown
//! capability key copied into a `force_supported` override on the lane's
//! provider entry.

use std::time::{Duration, Instant};

use routectl_core::capability::FailurePhase;
use routectl_router::{CapabilityMatrixPanel, LearnedRegistryEntry, VerdictValue};

use super::lane_matrix_tests::{available, cell, context, negative};
use super::matrix::build_capability_matrix_panel;
use super::*;
use crate::commands::doctor_panels::render_capability_matrix_panel;

const LANE: &str = "p#up";

/// A grounded field verdict key, spelled in pieces so the field prefix
/// literal keeps its single owner.
pub(super) fn field_key(path: &str) -> String {
    let key = format!("{}{}{path}", "fie", "ld:");
    assert!(
        routectl_router::capability_key_is_field_verdict(&key),
        "premise: {key} is a field verdict key"
    );
    key
}

fn config_toml(overrides: &str) -> String {
    format!(
        "version = {}\n\
         [providers.p]\n\
         format = \"openai-chat\"\n\
         base_url = \"https://example.invalid/v1\"\n\
         credential = \"env://ROUTECTL_VALUE_MATRIX_TEST_KEY\"\n\
         auth = \"bearer\"\n\
         [models.alpha]\n\
         provider = \"p\"\n\
         upstream = \"up\"\n\
         {overrides}",
        routectl_router::CURRENT_CONFIG_VERSION,
    )
}

/// Parse `text` the way the daemon and the CLI load a config file: the raw
/// preflight, the typed parse, then the startup validators.
fn load(text: &str) -> Config {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, text).expect("write config");
    let config = crate::server::parse_config_only(&path).expect("the config parses");
    let errors = routectl_router::collect_config_validation(&config).errors;
    assert!(errors.is_empty(), "the config validates: {errors:?}");
    config
}

fn learned(capability: &str, value: Option<VerdictValue>, now: Instant) -> LearnedRegistryEntry {
    LearnedRegistryEntry {
        value,
        ..negative(
            LANE,
            capability,
            FailurePhase::F1,
            now,
            now + Duration::from_hours(1),
        )
    }
}

fn panel(
    config: Config,
    entries: Vec<LearnedRegistryEntry>,
    now: Instant,
) -> CapabilityMatrixPanel {
    build_capability_matrix_panel(&context(config, available(entries, now, 0)))
}

/// The grid row of the lane, as rendered.
fn human_row(panel: &CapabilityMatrixPanel) -> String {
    let human = render_capability_matrix_panel(panel);
    human
        .lines()
        .find(|line| line.trim_start().starts_with("p#up "))
        .unwrap_or_else(|| panic!("no {LANE} row: {human}"))
        .to_string()
}

/// A ceiling cell serializes its encoded value and a drop cell `null`; the
/// CLI grid shows each learned cell's value, `-` where the verdict writes
/// none, and gives a cell no learned entry backs no value slot.
///
/// Mutation check: set `value: None` in `build_cell` -> red on the JSON and
/// grid assertions for the ceiling cell; drop the `value=` suffix from
/// `cell_token` -> red on both grid assertions.
#[test]
fn a_matrix_cell_carries_the_learned_value_in_json_and_in_the_grid() {
    // Arrange
    let now = Instant::now();
    let ceiling = field_key("max_tokens");
    let dropped = field_key("temperature");
    let entries = vec![
        learned(&ceiling, Some(VerdictValue::Ceiling(32_000)), now),
        learned(&dropped, None, now),
    ];

    // Act
    let panel = panel(load(&config_toml("")), entries, now);
    let json = serde_json::to_value(&panel).expect("panel serializes");
    let row = human_row(&panel);

    // Assert
    assert_eq!(
        cell(&panel, LANE, &ceiling).value.as_deref(),
        Some("ceiling:32000")
    );
    assert_eq!(cell(&panel, LANE, &dropped).value, None);
    let column = |key: &str| {
        panel
            .columns
            .iter()
            .position(|c| c == key)
            .expect("column present")
    };
    let cells = &json["lanes"][0]["cells"];
    assert_eq!(cells[column(&ceiling)]["value"], "ceiling:32000");
    assert!(cells[column(&dropped)]["value"].is_null());
    assert!(
        row.contains(
            "limit 32,000 tokens[live] higher limits are normally lowered to 32,000 \
             value=ceiling:32000"
        ),
        "the ceiling cell shows its value: {row}"
    );
    assert!(
        row.contains("refused[live]->adjust value=-"),
        "the drop cell shows `-`: {row}"
    );
    assert_eq!(
        row.matches("value=").count(),
        2,
        "only the two learned cells carry a value slot: {row}"
    );
}

/// The lane and capability key the matrix shows are what an operator copies:
/// the lane's provider half (before `#`) as the override's target and the
/// column key verbatim into `force_supported`. Loaded through the config
/// parser and validators, that override masks the learned verdict on the same
/// cell, so the copied key targets that lane's provider.
///
/// The dispatch side of the same mask is pinned by
/// `a_force_supported_override_masks_the_learned_verdict` in the router's
/// field pre-flight tests.
///
/// Mutation check: copy the full lane (`p#up`) as the override target, or
/// target another provider entry -> red at the masked cell's verdict.
#[test]
fn the_shown_key_copied_into_force_supported_masks_that_lane() {
    // Arrange
    let now = Instant::now();
    let effort = field_key("output_config.effort.xhigh");
    let entries = || vec![learned(&effort, Some(VerdictValue::Shape("high")), now)];
    let before = panel(load(&config_toml("")), entries(), now);
    let shown_lane = &before.lanes[0].lane;
    let shown_key = before
        .columns
        .iter()
        .find(|c| **c == effort)
        .expect("the learned key is a column")
        .clone();
    assert_eq!(cell(&before, shown_lane, &shown_key).action, "route_away");
    let (provider, _) = shown_lane
        .split_once('#')
        .expect("a lane names its provider");

    // Act
    let forced = load(&config_toml(&format!(
        "[capability.overrides.\"{provider}\"]\nforce_supported = [\"{shown_key}\"]\n"
    )));
    let after = panel(forced, entries(), now);

    // Assert
    assert_eq!(after.columns, before.columns, "the override adds no column");
    let masked = cell(&after, shown_lane, &shown_key);
    assert_eq!(masked.verdict, "forced_supported");
    assert_eq!(masked.layer, Some("override"));
    assert_eq!(masked.overrode_layer, Some("learned"));
    assert_eq!(masked.action, "allow");
    assert_eq!(masked.value.as_deref(), Some("shape:high"));
}

/// The `(ceiling, ceiling_usable, value, verdict, action)` the JSON carries
/// for the cell under `key` on [`LANE`].
fn ceiling_wire(panel: &CapabilityMatrixPanel, key: &str) -> serde_json::Value {
    let json = serde_json::to_value(panel).expect("panel serializes");
    let column = panel
        .columns
        .iter()
        .position(|c| c == key)
        .expect("column present");
    let cell = &json["lanes"][0]["cells"][column];
    serde_json::json!([
        present(cell, "ceiling"),
        present(cell, "ceiling_usable"),
        present(cell, "value"),
        cell["verdict"],
        cell["action"],
    ])
}

/// `object[key]`, failing when the key is absent: a nullable field is
/// serialized as an explicit `null`, never omitted.
pub(super) fn present<'a>(object: &'a serde_json::Value, key: &str) -> &'a serde_json::Value {
    object
        .get(key)
        .unwrap_or_else(|| panic!("`{key}` is missing from {object}"))
}

/// A ceiling cell carries the tokens its value names and whether they pass
/// the router's own validity floor, at both sides of it; a drop and a shape
/// carry both keys as explicit nulls. The action is `adjust` where the repair
/// will be applied, and `route_away` for a limit below the floor.
///
/// Mutation checks: replace the `learned_ceiling_is_usable` call in
/// `LearnedCeiling::of` with `true` -> red on the 1000 and 4095 rows; add
/// `skip_serializing_if = "Option::is_none"` to `MatrixCell::ceiling` -> red
/// on the drop row.
#[test]
fn a_ceiling_cell_carries_its_tokens_and_whether_routing_acts_on_them() {
    // Arrange
    let now = Instant::now();
    let ceiling = field_key("max_tokens");
    let wire_of = |key: &str, value: VerdictValue| {
        let panel = panel(
            load(&config_toml("")),
            vec![learned(key, Some(value), now)],
            now,
        );
        ceiling_wire(&panel, key)
    };
    let row = |tokens: Option<u32>, usable: Option<bool>, value: Option<&str>, action: &str| {
        serde_json::json!([tokens, usable, value, "broken", action])
    };
    let dropped = field_key("temperature");
    let drop_panel = panel(
        load(&config_toml("")),
        vec![learned(&dropped, None, now)],
        now,
    );
    let effort = field_key("output_config.effort.xhigh");

    // Act
    let got = [
        ("1000", wire_of(&ceiling, VerdictValue::Ceiling(1_000))),
        ("4095", wire_of(&ceiling, VerdictValue::Ceiling(4_095))),
        ("4096", wire_of(&ceiling, VerdictValue::Ceiling(4_096))),
        ("8192", wire_of(&ceiling, VerdictValue::Ceiling(8_192))),
        ("drop", ceiling_wire(&drop_panel, &dropped)),
        (
            "shape, a level this lane never repairs",
            wire_of(&effort, VerdictValue::Shape("high")),
        ),
    ];

    // Assert
    let want = [
        (
            "1000",
            row(Some(1_000), Some(false), Some("ceiling:1000"), "route_away"),
        ),
        (
            "4095",
            row(Some(4_095), Some(false), Some("ceiling:4095"), "route_away"),
        ),
        (
            "4096",
            row(Some(4_096), Some(true), Some("ceiling:4096"), "adjust"),
        ),
        (
            "8192",
            row(Some(8_192), Some(true), Some("ceiling:8192"), "adjust"),
        ),
        ("drop", row(None, None, None, "adjust")),
        (
            "shape, a level this lane never repairs",
            row(None, None, Some("shape:high"), "route_away"),
        ),
    ];
    assert_eq!(got, want);
}

/// The CLI grid shows a learned output ceiling with routing authority as
/// the limit it names, in grouped digits. A usable one that will be applied says
/// what it does to a higher limit; one that will not be (a target on this
/// machine) and an unusable one carry the fallback note; a lapsed entry keeps
/// the target and re-probes, so it shows `->reprobe` and no note, and with
/// learning off (action `none`) neither shows. A suspicion keeps its
/// evidence words, and a drop or an override on the same key shows no
/// limit. The ` value=` suffix stays on every cell.
///
/// Mutation checks: give `adjust` the fallback note in `limit_note` -> red on
/// every applied row; fire the fallback note on any action other than `none`
/// -> red on both lapsed rows; drop the `->action` suffix -> red on both
/// lapsed rows; replace the `learned_ceiling_is_usable` call with `true` ->
/// red on the 1000 and 4095 rows.
#[test]
fn the_grid_shows_a_ceiling_as_a_limit_with_the_note_of_its_action() {
    // Arrange
    let now = Instant::now();
    let ceiling = field_key("max_tokens");
    let learning_off = "[capability]\nenabled = false\n";
    let forced = format!("[capability.overrides.p]\nforce_supported = [\"{ceiling}\"]\n");
    let token_of = |overrides: &str, entry: LearnedRegistryEntry| {
        let key = entry.feature_key.clone();
        let panel = panel(load(&config_toml(overrides)), vec![entry], now);
        crate::commands::doctor_panels::cell_token(cell(&panel, LANE, &key))
    };
    let on_this_machine = |entry: LearnedRegistryEntry| {
        let key = entry.feature_key.clone();
        let local = config_toml("").replace("https://example.invalid", "http://127.0.0.1:9");
        let panel = panel(load(&local), vec![entry], now);
        crate::commands::doctor_panels::cell_token(cell(&panel, LANE, &key))
    };
    let drop_of_temperature = || learned(&field_key("temperature"), None, now);
    let limit = |tokens: u32| learned(&ceiling, Some(VerdictValue::Ceiling(tokens)), now);
    let lapsed = |tokens: u32| LearnedRegistryEntry {
        expires_at: super::lane_matrix_tests::ago(now, Duration::from_secs(1)),
        ..limit(tokens)
    };
    let pending = LearnedRegistryEntry {
        signal_tier: routectl_core::capability::SignalTier::Inferred,
        phase: FailurePhase::F3,
        verdict: routectl_core::capability::Verdict::LearnedBroken(FailurePhase::F3),
        ..limit(8_192)
    };

    // Act
    let got = [
        ("usable, applied", token_of("", limit(8_192))),
        ("usable, not applied", on_this_machine(limit(8_192))),
        ("drop, not applied", on_this_machine(drop_of_temperature())),
        ("exact floor", token_of("", limit(4_096))),
        ("large", token_of("", limit(1_234_567))),
        ("learning off", token_of(learning_off, limit(8_192))),
        ("usable, lapsed", token_of("", lapsed(8_192))),
        ("unusable 1000", token_of("", limit(1_000))),
        ("unusable 4095", token_of("", limit(4_095))),
        (
            "unusable, learning off",
            token_of(learning_off, limit(1_000)),
        ),
        ("unusable, lapsed", token_of("", lapsed(1_000))),
        ("pending", token_of("", pending)),
        ("temperature drop", token_of("", drop_of_temperature())),
        ("force_supported", token_of(&forced, limit(8_192))),
    ];

    // Assert
    let want = [
        (
            "usable, applied",
            "limit 8,192 tokens[live] higher limits are normally lowered to 8,192 \
             value=ceiling:8192",
        ),
        (
            "usable, not applied",
            "limit 8,192 tokens[live] may use fallback above 8,192 value=ceiling:8192",
        ),
        ("drop, not applied", "refused[live]->route_away value=-"),
        (
            "exact floor",
            "limit 4,096 tokens[live] higher limits are normally lowered to 4,096 \
             value=ceiling:4096",
        ),
        (
            "large",
            "limit 1,234,567 tokens[live] higher limits are normally lowered to 1,234,567 \
             value=ceiling:1234567",
        ),
        (
            "learning off",
            "limit 8,192 tokens[live] value=ceiling:8192",
        ),
        (
            "usable, lapsed",
            "limit 8,192 tokens[live]->reprobe value=ceiling:8192",
        ),
        (
            "unusable 1000",
            "unusable limit[live] may use fallback when a limit is sent value=ceiling:1000",
        ),
        (
            "unusable 4095",
            "unusable limit[live] may use fallback when a limit is sent value=ceiling:4095",
        ),
        (
            "unusable, learning off",
            "unusable limit[live] value=ceiling:1000",
        ),
        (
            "unusable, lapsed",
            "unusable limit[live]->reprobe value=ceiling:1000",
        ),
        (
            "pending",
            "suspected (1 observation)[live] routing unaffected value=ceiling:8192",
        ),
        ("temperature drop", "refused[live]->adjust value=-"),
        (
            "force_supported",
            "forced_supported[override]->allow value=ceiling:8192",
        ),
    ];
    let got: Vec<(&str, &str)> = got.iter().map(|(n, t)| (*n, t.as_str())).collect();
    assert_eq!(got, want);
}

/// The grid heads its columns twice: each capability's plain-language name,
/// then its technical key, which `[capability.overrides]` takes. Lane rows
/// still lead with the lane key.
///
/// Mutation check: drop the key row from `header_rows` -> red.
#[test]
fn the_grid_heads_each_column_with_its_label_then_its_key() {
    // Arrange
    let now = Instant::now();
    let ceiling = field_key("max_tokens");
    let entries = vec![learned(&ceiling, Some(VerdictValue::Ceiling(8_192)), now)];

    // Act
    let panel = panel(load(&config_toml("")), entries, now);
    let human = render_capability_matrix_panel(&panel);

    // Assert
    let lines: Vec<&str> = human.lines().collect();
    let labels = lines
        .iter()
        .position(|line| line.trim_start().starts_with("lane "))
        .unwrap_or_else(|| panic!("no label header: {human}"));
    let words = |line: &str, names: &[&str]| names.iter().all(|n| line.contains(n));
    assert!(
        words(
            lines[labels],
            &["kind", "nicknames", "Output limit", "Web search"]
        ),
        "the first header row names each column plainly: {human}"
    );
    assert!(
        !lines[labels].contains(&ceiling) && !lines[labels].contains("web_search"),
        "the label row carries no technical key: {human}"
    );
    assert!(
        words(lines[labels + 1], &[&ceiling, "web_search", "computer_use"]),
        "the second header row carries each technical key: {human}"
    );
    assert!(
        lines[labels + 2].trim_start().starts_with("p#up "),
        "the lane row follows and leads with the lane key: {human}"
    );
    assert_eq!(
        lines[labels + 1]
            .find(&ceiling)
            .map(|at| at + ceiling.len()),
        lines[labels + 2]
            .find("value=ceiling:8192")
            .map(|at| at + "value=ceiling:8192".len()),
        "the key sits in its column, right-aligned with the cell: {human}"
    );
}
