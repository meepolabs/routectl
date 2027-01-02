//! The `restricted` flag of a `/status/models` capability cell: one row per
//! action and per tier, and the nicknames and lanes of one model.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier, Verdict};
use routectl_router::{
    Config, LearnedRefusalAnswers, LearnedRegistryEntry, OverrideRegistry, SeedClearMarker,
    beta_capability_key, shipped_beta_seed_scope,
};
use serde_json::{Value, json};

use super::super::health::fixture::field_key;
use super::super::panel_fixtures::{FIXTURE_NOW_MS, fixture_config};
use super::capability_cell;
use super::fixture::learned_entry;
use crate::commands::doctor::capability_columns;
use crate::lane_cell::{CellSources, LearnedSnapshot, lane_metas, resolve_lanes};

const SONNET: &str = "anthropic#claude-sonnet-4-5";
const SEAT: &str = "claude-seat#claude-sonnet-4-5";
const GLM: &str = "compat#glm-5";
const BED: &str = "bed#anthropic.claude-test-v1:0";
/// A Converse lane to a model that takes no beta flags.
const NO_FLAGS: &str = "conv#meta.test-v1:0";
/// A server on this machine: its refusals are repaired, and none is acted on
/// before sending.
const NEAR: &str = "near#test-model";

/// The fixture config with `overrides` in place of its own, and a model on
/// [`NO_FLAGS`] and on [`NEAR`].
fn config(overrides: &str) -> Config {
    let mut config = fixture_config();
    let extra: Config = toml::from_str(&format!(
        "version = {}\n\
         [providers.conv]\nformat = \"bedrock-converse\"\n\
         cloud = {{ name = \"aws\", region = \"us-east-1\" }}\n\
         credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n\
         [models.noflags]\nprovider = \"conv\"\nupstream = \"meta.test-v1:0\"\n\
         [providers.near]\nformat = \"openai-chat\"\n\
         base_url = \"http://127.0.0.1:9/v1\"\n\
         credential = \"literal:k\"\nauth = \"bearer\"\n\
         [models.nearby]\nprovider = \"near\"\nupstream = \"test-model\"\n{overrides}",
        routectl_router::CURRENT_CONFIG_VERSION
    ))
    .expect("the extra config parses");
    config.providers.extend(extra.providers);
    config.models.extend(extra.models);
    config.capability.overrides = extra.capability.overrides;
    config
}

/// `unsupported` or `force_supported` on `spec`.
fn listing(spec: &str, list: &str, key: &str) -> String {
    format!("[capability.overrides.\"{spec}\"]\n{list} = [\"{key}\"]\n")
}

fn refused(lane: &str, key: &str, now: Instant) -> LearnedRegistryEntry {
    learned_entry(
        lane,
        key.to_owned(),
        Verdict::LearnedBroken(FailurePhase::F1),
        now,
    )
}

fn lapsed(lane: &str, key: &str, now: Instant) -> LearnedRegistryEntry {
    LearnedRegistryEntry {
        expires_at: now.checked_sub(Duration::from_secs(1)).expect("a lapse"),
        ..refused(lane, key, now)
    }
}

/// Seen once on an inferred signal.
fn suspected(lane: &str, key: &str, now: Instant) -> LearnedRegistryEntry {
    LearnedRegistryEntry {
        signal_tier: SignalTier::Inferred,
        observations: 1,
        ..refused(lane, key, now)
    }
}

/// A corroborated live suspicion that a capability is ignored.
fn advisory(lane: &str, key: &str, now: Instant) -> LearnedRegistryEntry {
    LearnedRegistryEntry {
        signal_tier: SignalTier::Inferred,
        observations: 2,
        phase: FailurePhase::F3,
        source: EvidenceSource::Live,
        verdict: Verdict::LearnedBroken(FailurePhase::F3),
        ..refused(lane, key, now)
    }
}

fn verified(lane: &str, key: &str, now: Instant) -> LearnedRegistryEntry {
    learned_entry(lane, key.to_owned(), Verdict::VerifiedWorking, now)
}

/// The served `lane` cell of `key`, with the shipped seed in force.
fn cell(
    config: &Config,
    entries: &[LearnedRegistryEntry],
    seed_clears: &[SeedClearMarker],
    now: Instant,
    (lane, key): (&str, &str),
) -> Value {
    let overrides = OverrideRegistry::build(config);
    let answers = LearnedRefusalAnswers::at_start(config, entries, now);
    let sources = CellSources {
        config,
        overrides: &overrides,
        learned: LearnedSnapshot {
            entries,
            now: Some((now, FIXTURE_NOW_MS)),
            refusal_answers: &answers,
            seed_clears,
        },
        beta_seed: shipped_beta_seed_scope(),
    };
    let metas = lane_metas(config, entries);
    let columns = capability_columns(sources.beta_seed, &metas, entries, &overrides);
    let lanes = resolve_lanes(&metas, &columns, &sources);
    let resolved = lanes
        .iter()
        .find(|resolved| resolved.lane == lane)
        .unwrap_or_else(|| panic!("no lane {lane}"));
    let cell = resolved
        .cells
        .iter()
        .find(|cell| cell.capability == key)
        .unwrap_or_else(|| panic!("no {lane} {key} cell"));
    serde_json::to_value(capability_cell(cell)).expect("a cell serializes")
}

/// What one lane's cell resolves to: its action, the tier it shows and whether
/// it is restricted.
struct Case {
    name: &'static str,
    overrides: String,
    learning: bool,
    entries: Vec<LearnedRegistryEntry>,
    clears: Vec<SeedClearMarker>,
    at: (&'static str, String),
    want: (&'static str, Option<&'static str>, bool),
}

fn cases(now: Instant) -> Vec<Case> {
    let flag = beta_capability_key("some-flag-2026-01-01").expect("a well-formed flag");
    let seeded = shipped_beta_seed_scope()
        .seeded_keys()
        .into_iter()
        .next()
        .expect("the shipped seed names a flag");
    let case = |name, at: (&'static str, &str), want| Case {
        name,
        overrides: String::new(),
        learning: true,
        entries: Vec::new(),
        clears: Vec::new(),
        at: (at.0, at.1.to_owned()),
        want,
    };
    let learned = |name, entry: LearnedRegistryEntry, lane: &'static str, want| Case {
        entries: vec![entry.clone()],
        ..case(name, (lane, &entry.feature_key), want)
    };
    let overridden = |name, list: &str, (lane, key): (&'static str, &str), want| Case {
        overrides: listing(lane.split_once('#').expect("a lane key").0, list, key),
        ..case(name, (lane, key), want)
    };
    let temperature = field_key("temperature");
    let one_call = field_key("parallel_tool_calls");
    vec![
        overridden(
            "a dropped target",
            "unsupported",
            (SONNET, "computer_use"),
            ("drop", Some("override"), true),
        ),
        overridden(
            "a dropped target that is not sent the tool",
            "unsupported",
            (GLM, "computer_use"),
            ("drop", Some("override"), true),
        ),
        overridden(
            "a drop no request meets",
            "unsupported",
            (SONNET, "thinking"),
            ("drop", Some("override"), false),
        ),
        overridden(
            "a drop on a lane that leaves the search out",
            "unsupported",
            (GLM, "web_search"),
            ("drop", Some("override"), false),
        ),
        overridden(
            "a flag withheld by config",
            "unsupported",
            (SONNET, &flag),
            ("withhold", Some("override"), true),
        ),
        overridden(
            "a flag withheld where none is sent",
            "unsupported",
            (GLM, &flag),
            ("withhold", Some("override"), false),
        ),
        overridden(
            "supported by config",
            "force_supported",
            (SONNET, "computer_use"),
            ("allow", Some("override"), false),
        ),
        Case {
            learning: false,
            ..overridden(
                "a dropped target with learning off",
                "unsupported",
                (SONNET, "computer_use"),
                ("drop", Some("override"), true),
            )
        },
        learned(
            "a refused tool",
            refused(SONNET, "web_search", now),
            SONNET,
            ("route_away", Some("learned"), true),
        ),
        learned(
            "a refused tool the lane is never sent",
            refused(GLM, "web_search", now),
            GLM,
            ("route_away", Some("learned"), false),
        ),
        learned(
            "a removed setting",
            refused(GLM, &temperature, now),
            GLM,
            ("adjust", Some("learned"), true),
        ),
        learned(
            "a setting repaired only after a refusal",
            refused(NEAR, &one_call, now),
            NEAR,
            ("adjust", Some("learned"), false),
        ),
        learned(
            "a stripped block",
            refused(SONNET, "tool_changes", now),
            SONNET,
            ("strip", Some("learned"), true),
        ),
        learned(
            "a stripped block the lane is never sent",
            refused(GLM, "tool_changes", now),
            GLM,
            ("strip", Some("learned"), false),
        ),
        learned(
            "a refused flag",
            refused(SONNET, &flag, now),
            SONNET,
            ("withhold", Some("learned"), true),
        ),
        learned(
            "due for a re-test",
            lapsed(GLM, &temperature, now),
            GLM,
            ("reprobe", Some("learned"), false),
        ),
        learned(
            "verified",
            verified(SONNET, "web_search", now),
            SONNET,
            ("allow", Some("learned"), false),
        ),
        learned(
            "a suspicion",
            suspected(SONNET, "web_search", now),
            SONNET,
            ("none", Some("learned"), false),
        ),
        learned(
            "an advisory suspicion",
            advisory(SONNET, "web_search", now),
            SONNET,
            ("none", Some("learned"), false),
        ),
        Case {
            learning: false,
            ..learned(
                "a refusal with learning off",
                refused(SONNET, "web_search", now),
                SONNET,
                ("none", Some("learned"), false),
            )
        },
        case(
            "nothing known",
            (SONNET, "web_search"),
            ("none", None, false),
        ),
        case(
            "the shipped default",
            (BED, &seeded),
            ("withhold", Some("seed"), false),
        ),
        Case {
            learning: false,
            ..case(
                "the shipped default with learning off",
                (BED, &seeded),
                ("withhold", Some("seed"), false),
            )
        },
        Case {
            learning: false,
            ..learned(
                "the default under a refusal not in use",
                refused(BED, &seeded, now),
                BED,
                ("withhold", Some("learned"), false),
            )
        },
        learned(
            "the default under a suspicion",
            suspected(BED, &seeded, now),
            BED,
            ("withhold", Some("learned"), false),
        ),
        overridden(
            "a default the config repeats",
            "unsupported",
            (BED, &seeded),
            ("withhold", Some("override"), true),
        ),
        learned(
            "a refused flag the default names",
            refused(BED, &seeded, now),
            BED,
            ("withhold", Some("learned"), true),
        ),
        Case {
            entries: vec![refused(BED, &seeded, now)],
            ..overridden(
                "a default the config repeats over a refusal",
                "unsupported",
                (BED, &seeded),
                ("withhold", Some("override"), true),
            )
        },
        Case {
            clears: vec![SeedClearMarker {
                state_key: BED.to_owned(),
                feature_key: seeded.clone(),
                provider_kind: "bedrock".into(),
            }],
            ..case(
                "a cleared default",
                (BED, &seeded),
                ("allow", Some("seed"), false),
            )
        },
        case(
            "a model that takes no flags",
            (NO_FLAGS, &seeded),
            ("withhold", Some("representability"), false),
        ),
        overridden(
            "an override on a model that takes no flags",
            "unsupported",
            (NO_FLAGS, &seeded),
            ("withhold", Some("representability"), false),
        ),
    ]
}

/// Every action and every tier: restricted exactly where a learned refusal or
/// an override drops the lane, tries it later, or leaves out or changes the
/// capability before sending, and dispatch does so on that lane. The tier that
/// acts decides, also where the cell shows another: a shipped default under
/// learned evidence without force shows the learned tier.
///
/// Mutation checks: count a learned action with no effect in `restricts` ->
/// red; answer true for any acting override there -> red on the three rules no
/// request meets; count the seed tier, or the representability tier, there ->
/// red.
#[test]
fn a_cell_is_restricted_exactly_where_a_learned_or_user_rule_acts_on_the_lane() {
    // Arrange
    let now = Instant::now();
    let cases = cases(now);
    let actions: BTreeSet<&str> = cases.iter().map(|case| case.want.0).collect();
    assert_eq!(
        actions,
        BTreeSet::from([
            "adjust",
            "allow",
            "drop",
            "none",
            "reprobe",
            "route_away",
            "strip",
            "withhold",
        ]),
        "one row per action"
    );
    let mut wrong = Vec::new();
    for case in cases {
        let mut config = config(&case.overrides);
        config.capability.enabled = case.learning;

        // Act
        let got = cell(
            &config,
            &case.entries,
            &case.clears,
            now,
            (case.at.0, &case.at.1),
        );

        let got = json!([got["action"], got["layer"], got["restricted"]]);
        let want = json!(case.want);
        if got != want {
            wrong.push(format!("{}: {got}, want {want}", case.name));
        }
    }

    // Assert
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A pinned flag is sent whatever the shipped default says.
#[test]
fn a_pinned_flag_is_not_restricted() {
    let seeded = shipped_beta_seed_scope().seeded_keys();
    let flag = routectl_router::beta_flag_of(&seeded[0]).expect("a flag");
    let mut config = config("");
    config
        .models
        .get_mut("bedclaude")
        .expect("the Bedrock model")
        .header_extras
        .insert("anthropic-beta".into(), flag.to_owned());

    let got = cell(&config, &[], &[], Instant::now(), (BED, &seeded[0]));

    assert_eq!(
        json!([got["action"], got["layer"], got["restricted"]]),
        json!(["allow", "pin", false])
    );
}

/// Two nicknames on a lane with a shipped default, one of them with an override
/// that repeats it: restricted, in either name order, although both withhold
/// the flag and the cell names no single tier. Without the override it is not.
///
/// Mutation check: read the first nickname alone in `LaneCell::is_restricted`
/// -> red on the last-named one.
#[test]
fn an_override_on_one_nickname_restricts_a_lane_the_default_covers() {
    let now = Instant::now();
    let seeded = shipped_beta_seed_scope().seeded_keys();
    let key = seeded.first().expect("the shipped seed names a flag");
    let own = |name: &str| listing(&format!("bed:{name}"), "unsupported", key);
    for (name, overrides, layer, restricted) in [
        ("the first by name", own("a-first"), None, true),
        ("the last by name", own("z-last"), None, true),
        ("neither", String::new(), Some("seed"), false),
    ] {
        // Arrange
        let mut config = config(&overrides);
        let model = config
            .models
            .remove("bedclaude")
            .expect("the Bedrock model");
        for nickname in ["a-first", "z-last"] {
            config.models.insert(nickname.into(), model.clone());
        }

        // Act
        let got = cell(&config, &[], &[], now, (BED, key));

        // Assert
        assert_eq!(
            json!([got["action"], got["layer"], got["restricted"]]),
            json!(["withhold", layer, restricted]),
            "{name}"
        );
    }
}

/// Several nicknames on one lane: one restricted among free ones is enough, in
/// either name order, and a difference that restricts none of them is not. The
/// other lane of the same model keeps its own answer.
///
/// Mutation check: read the first nickname alone in `LaneCell::is_restricted`
/// -> red on the last-named one.
#[test]
fn one_restricted_nickname_restricts_its_lane_and_a_mere_difference_does_not() {
    let now = Instant::now();
    let refusal = [refused(SONNET, "web_search", now)];
    let thinking = |name: &str| listing(&format!("anthropic:{name}"), "unsupported", "thinking");
    let computer =
        |name: &str| listing(&format!("anthropic:{name}"), "unsupported", "computer_use");
    let forced = |names: [&str; 2]| {
        names
            .map(|name| {
                listing(
                    &format!("anthropic:{name}"),
                    "force_supported",
                    "web_search",
                )
            })
            .concat()
    };
    for (name, overrides, entries, key, restricted) in [
        (
            "the first by name",
            computer("a-first"),
            &[][..],
            "computer_use",
            true,
        ),
        (
            "the last by name",
            computer("z-last"),
            &[][..],
            "computer_use",
            true,
        ),
        (
            "one not exempted",
            forced(["a-first", "z-last"]),
            &refusal[..],
            "web_search",
            true,
        ),
        (
            "a rule no request meets",
            thinking("a-first"),
            &[][..],
            "thinking",
            false,
        ),
    ] {
        // Arrange
        let mut config = config(&overrides);
        for nickname in ["a-first", "z-last"] {
            let model = config.models["sonnet"].clone();
            config.models.insert(nickname.into(), model);
        }

        // Act
        let own = cell(&config, entries, &[], now, (SONNET, key));
        let other = cell(&config, entries, &[], now, (SEAT, key));

        // Assert
        assert_eq!(own["action"], "mixed", "{name}: premise");
        assert_eq!(own["restricted"], restricted, "{name}");
        assert_eq!(other["restricted"], false, "{name}: the other lane");
    }
}
