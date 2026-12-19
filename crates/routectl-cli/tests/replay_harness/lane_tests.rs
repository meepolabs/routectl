use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::common::replay::{
    Divergence, DivergenceKind,
    json_diff::diff_all,
    lane::{
        ANTHROPIC_FIDELITY_LANE, BEDROCK_API_SHAPES, COUNTER_DELTA_LOCK, Dialect, EGRESS_KINDS,
        EgressLane, Exception, ExceptionKind, INGRESS_IDS, LaneClass, LaneError, LaneKey,
        MCP_TOOL_RENAME_ID, SymbolError, ToolIdentityError, all_exceptions, class_for_dialects,
        count_fn_definitions, egress_lane_from_fixture_kind, egress_lane_from_token,
        exceptions_for_lane, ingress_dialect, lane_class, normalize_ingress_for_lane,
        resolve_egress, resolve_site_symbol, tool_identity_preserved, unexplained, workspace_root,
    },
    loader,
};

// ---------- class derivation ----------

#[test]
fn lane_class_is_fidelity_when_the_two_ends_share_a_dialect() {
    for (ingress, kind, api_shape) in [
        ("anthropic", "anthropic-api", None),
        ("anthropic", "bedrock", Some("invoke")),
        ("openai", "openai-compat", None),
        ("openai-responses", "openai-responses", None),
    ] {
        let class = lane_class(ingress, kind, api_shape).expect("known lane");

        assert_eq!(
            class,
            LaneClass::Fidelity,
            "{ingress} -> {kind}/{api_shape:?} shares a dialect"
        );
    }
}

#[test]
fn lane_class_is_translation_across_dialects() {
    for (ingress, kind, api_shape) in [
        ("anthropic", "openai-compat", None),
        ("anthropic", "gemini", None),
        ("anthropic", "bedrock", Some("converse")),
        ("openai", "anthropic-api", None),
        ("openai", "openai-responses", None),
        ("openai-responses", "openai-compat", None),
    ] {
        let class = lane_class(ingress, kind, api_shape).expect("known lane");

        assert_eq!(
            class,
            LaneClass::Translation,
            "{ingress} -> {kind}/{api_shape:?} crosses a dialect boundary"
        );
    }
}

#[test]
fn the_egress_dialect_map_has_six_rows() {
    assert_eq!(EgressLane::ALL.len(), 6);

    let tokens: Vec<&str> = EgressLane::ALL.into_iter().map(EgressLane::token).collect();

    assert_eq!(
        tokens,
        vec![
            "openai-compat",
            "anthropic-api",
            "bedrock-invoke",
            "bedrock-converse",
            "openai-responses",
            "gemini",
        ]
    );
}

#[test]
fn bedrock_splits_into_two_distinct_dialects_by_api_shape() {
    let invoke = resolve_egress("bedrock", Some("invoke")).expect("invoke resolves");
    let converse = resolve_egress("bedrock", Some("converse")).expect("converse resolves");

    assert_ne!(invoke, converse);
    assert_ne!(
        invoke.dialect(),
        converse.dialect(),
        "the two shapes are different dialects"
    );
    assert_eq!(invoke.dialect(), Dialect::AnthropicMessages);
    assert_eq!(converse.dialect(), Dialect::BedrockConverse);
}

// ---------- fail closed ----------

#[test]
fn an_unknown_ingress_token_errors_naming_the_value() {
    // Positive control: every token an ingress adapter emits resolves,
    // so the rejection below is a real boundary and not a broken map.
    for token in INGRESS_IDS {
        assert!(
            ingress_dialect(token).is_ok(),
            "known ingress `{token}` must resolve"
        );
    }

    let err = ingress_dialect("anthropic-api").expect_err("not an ingress token");

    assert_eq!(
        err,
        LaneError::UnknownIngress("anthropic-api".to_string()),
        "the error must carry the offending token"
    );
    assert!(err.to_string().contains("anthropic-api"), "got: {err}");
}

#[test]
fn an_unknown_egress_kind_errors_naming_the_value() {
    // Positive control: every kind_str token resolves (bedrock through
    // its shape), so no recognized kind lacks a dialect row.
    for kind in EGRESS_KINDS {
        if *kind == "bedrock" {
            for shape in BEDROCK_API_SHAPES {
                assert!(
                    resolve_egress(kind, Some(shape)).is_ok(),
                    "known lane `{kind}`/`{shape}` must resolve"
                );
            }
        } else {
            assert!(
                resolve_egress(kind, None).is_ok(),
                "known kind `{kind}` must resolve"
            );
        }
    }

    let err = resolve_egress("anthropic", None).expect_err("PROVIDER_KIND is not a kind_str");

    assert_eq!(
        err,
        LaneError::UnknownEgressKind("anthropic".to_string()),
        "the error must carry the offending kind"
    );
    assert!(err.to_string().contains("anthropic"), "got: {err}");
}

#[test]
fn egress_kinds_is_the_same_set_as_the_config_provider_kinds() {
    // Welds this module's hand-listed vocabulary to its source. Set
    // equality in BOTH directions, not a length or subset check:
    // a kind added to the config schema must gain a dialect row here,
    // and if `CONFIG_PROVIDER_KINDS` ever SHRINKS (it is cfg-gated per
    // provider feature, and a reduced-feature build is not a supported
    // routectl-cli target) this fails loudly instead of narrowing in
    // silence.
    let config: BTreeSet<&str> = routectl_router::CONFIG_PROVIDER_KINDS
        .iter()
        .copied()
        .collect();
    let harness: BTreeSet<&str> = EGRESS_KINDS.iter().copied().collect();

    let missing_here: Vec<&str> = config.difference(&harness).copied().collect();
    let missing_in_config: Vec<&str> = harness.difference(&config).copied().collect();

    assert!(
        missing_here.is_empty(),
        "provider kinds present in the config schema but absent from \
         EGRESS_KINDS: {missing_here:?} -- a kind an operator can write \
         as `kind = \"...\"` needs a dialect row in this module, or \
         every fixture on its lane fails as an unknown egress kind",
    );
    assert!(
        missing_in_config.is_empty(),
        "tokens present in EGRESS_KINDS but absent from the config \
         schema: {missing_in_config:?} -- this module must not invent \
         egress kinds no config can name",
    );
}

#[test]
fn bedrock_without_an_api_shape_is_unresolvable() {
    let err = resolve_egress("bedrock", None).expect_err("bedrock needs a shape");

    assert_eq!(err, LaneError::MissingApiShape);
}

#[test]
fn an_unknown_bedrock_api_shape_errors_naming_the_value() {
    let err = resolve_egress("bedrock", Some("invocation")).expect_err("unknown shape");

    assert_eq!(err, LaneError::UnknownApiShape("invocation".to_string()));
    assert!(err.to_string().contains("invocation"), "got: {err}");
}

#[test]
fn a_shapeless_kind_given_an_api_shape_errors_naming_both() {
    let err = resolve_egress("anthropic-api", Some("invoke")).expect_err("no shape on the kind");

    assert_eq!(
        err,
        LaneError::UnexpectedApiShape {
            kind: "anthropic-api".to_string(),
            api_shape: "invoke".to_string(),
        }
    );
    let rendered = err.to_string();
    assert!(rendered.contains("anthropic-api"), "got: {rendered}");
    assert!(rendered.contains("invoke"), "got: {rendered}");
}

#[test]
fn a_lane_token_round_trips_through_its_own_spelling() {
    for lane in EgressLane::ALL {
        assert_eq!(
            egress_lane_from_token(lane.token()).expect("own token resolves"),
            lane
        );
    }

    let err = egress_lane_from_token("bedrock").expect_err("the bare kind is not a lane token");

    assert_eq!(err, LaneError::UnknownEgressKind("bedrock".to_string()));
}

#[test]
fn a_lane_round_trips_through_its_fixture_spelling() {
    for lane in EgressLane::ALL {
        assert_eq!(
            egress_lane_from_fixture_kind(lane.fixture_kind())
                .expect("own fixture spelling resolves"),
            lane
        );
    }

    assert_eq!(EgressLane::AnthropicApi.fixture_kind(), "anthropic");
}

// ---------- table shape ----------

#[test]
fn every_exception_carries_a_lane_an_id_a_reason_and_a_site_symbol() {
    for entry in all_exceptions() {
        assert!(!entry.id.is_empty(), "an entry has no id");
        assert!(!entry.reason.is_empty(), "`{}` has no reason", entry.id);
        assert!(
            !entry.site_symbol.is_empty(),
            "`{}` has no site_symbol",
            entry.id
        );
        assert!(
            !entry.site_path.is_empty(),
            "`{}` has no site_path",
            entry.id
        );
        // The entry's OWN lane, not a hardcoded one: a future entry on
        // another lane must be validated against the lane it claims.
        assert!(
            lane_class(entry.lane.ingress, entry.lane.egress, None).is_ok(),
            "`{}` names an unresolvable lane ({} -> {})",
            entry.id,
            entry.lane.ingress,
            entry.lane.egress
        );
    }
}

#[test]
fn the_anthropic_fidelity_lane_carries_two_normalizers_and_six_matchers() {
    let entries = exceptions_for_lane(&ANTHROPIC_FIDELITY_LANE);

    let kinds: Vec<(&str, ExceptionKind)> = entries.iter().map(|e| (e.id, e.kind())).collect();
    assert_eq!(
        kinds,
        vec![
            ("system-turn-lift", ExceptionKind::Normalizer),
            ("thinking-temperature-clamp", ExceptionKind::Matcher),
            ("model-alias-suffix-resolved", ExceptionKind::Matcher),
            ("disabled-thinking-dropped", ExceptionKind::Matcher),
            ("billing-system-block-stripped", ExceptionKind::Normalizer),
            ("auto-cache-breakpoint-injected", ExceptionKind::Matcher),
            ("oauth-sampling-stripped", ExceptionKind::Matcher),
            ("mcp-tool-name-prefixed", ExceptionKind::Matcher),
        ],
        "the length-changing entries must be NORMALIZERS and the in-place \
         value changes MATCHERS",
    );
}

// ---------- symbol resolution ----------

#[test]
fn the_search_tree_is_actually_present() {
    // Guards every negative below. An unresolvable workspace root
    // yields an empty search corpus, which makes "this symbol is
    // absent" true for free -- the paired controls would then pass
    // while proving nothing.
    let root = workspace_root().expect("the workspace root must resolve");

    assert!(
        root.join("crates").is_dir(),
        "{} holds no crates/ tree",
        root.display()
    );
}

#[test]
fn every_site_symbol_resolves_at_its_cited_path() {
    for entry in all_exceptions() {
        assert!(
            resolve_site_symbol(entry.site_symbol, entry.site_path).is_ok(),
            "`{}` cites `{}` in `{}`: {}",
            entry.id,
            entry.site_symbol,
            entry.site_path,
            resolve_site_symbol(entry.site_symbol, entry.site_path)
                .expect_err("just asserted it fails")
        );
    }
}

#[test]
fn the_resolver_rejects_a_symbol_absent_from_the_cited_file() {
    // Paired control: the check above must be able to fail. The file is
    // real (so this is not the unreadable-path branch) and the symbol
    // is not in it.
    let err = resolve_site_symbol(
        "lift_legacy_system_stripped_v2",
        "crates/routectl-providers/src/anthropic_api/system.rs",
    )
    .expect_err("a nonexistent symbol must not resolve");

    assert_eq!(
        err,
        SymbolError::SymbolNotInSitePath {
            symbol: "lift_legacy_system_stripped_v2".to_string(),
            site_path: "crates/routectl-providers/src/anthropic_api/system.rs".to_string(),
        }
    );
}

#[test]
fn the_resolver_rejects_a_real_symbol_cited_against_the_wrong_file() {
    // The homonym trap, made concrete:
    // `ensure_min_tool_result_content` is defined in BOTH the
    // anthropic-api and the Bedrock-Converse egress. A
    // search-the-whole-tree check cannot tell them apart, so deleting
    // the cited one would leave it green. Pinning the path is what
    // makes the citation falsifiable.
    let symbol = "ensure_min_tool_result_content";
    let cited = "crates/routectl-providers/src/anthropic_api/messages.rs";
    let homonym = "crates/routectl-providers/src/bedrock/converse/messages.rs";

    // Positive control: the symbol really is defined in BOTH files, so
    // the rejection below is about the path pin and not about the
    // symbol being absent everywhere.
    assert!(resolve_site_symbol(symbol, cited).is_ok());
    assert!(resolve_site_symbol(symbol, homonym).is_ok());

    // A citation pointing at a THIRD file must fail even though the
    // symbol exists elsewhere in the tree.
    let err = resolve_site_symbol(symbol, "crates/routectl-providers/src/anthropic_api/mod.rs")
        .expect_err("the symbol is not defined in mod.rs");

    assert!(
        matches!(err, SymbolError::SymbolNotInSitePath { .. }),
        "got: {err:?}"
    );
}

#[test]
fn the_resolver_rejects_an_unreadable_site_path() {
    let err = resolve_site_symbol("whatever", "crates/does/not/exist.rs")
        .expect_err("a missing file must not resolve");

    assert_eq!(
        err,
        SymbolError::SitePathUnreadable("crates/does/not/exist.rs".to_string())
    );
}

#[test]
fn a_test_only_definition_does_not_satisfy_a_citation() {
    // This very file defines `fn a_test_only_definition_...`, and the
    // workspace tree includes it. A whole-tree search would resolve a
    // symbol that survives only as a test helper; requiring the cited
    // production path does not.
    let err = resolve_site_symbol(
        "a_test_only_definition_does_not_satisfy_a_citation",
        "crates/routectl-providers/src/anthropic_api/extras.rs",
    )
    .expect_err("a test fn must not satisfy a production citation");

    assert!(
        matches!(err, SymbolError::SymbolNotInSitePath { .. }),
        "got: {err:?}"
    );
}

#[test]
fn the_definition_counter_distinguishes_absent_unique_and_duplicated() {
    // Backs the ambiguity arm of `resolve_site_symbol`: a citation is
    // only unique if the file defines the symbol exactly once. Driven
    // through the counter directly because no production file in the
    // tree currently defines one symbol twice, and manufacturing one
    // would be a worse test than pinning the arithmetic.
    assert_eq!(count_fn_definitions("fn other() {}", "target"), 0);
    assert_eq!(count_fn_definitions("pub fn target() {}", "target"), 1);
    assert_eq!(
        count_fn_definitions("fn target<T>(x: T) {}", "target"),
        1,
        "the generic form counts"
    );
    assert_eq!(
        count_fn_definitions("fn target() {}\n#[cfg(x)]\nfn target() {}", "target"),
        2,
        "two definitions must be detectable so the citation can be called ambiguous"
    );
    assert_eq!(
        count_fn_definitions("fn target_suffixed() {}", "target"),
        0,
        "a longer name that merely starts with the symbol is not a definition"
    );
}

#[test]
fn a_fixture_provider_kind_resolves_including_the_older_anthropic_spelling() {
    // The vocabulary trap this bridge exists for: a fixture's
    // meta.provider_kind is the in-crate PROVIDER_KIND spelling, in
    // which the Anthropic Messages egress is `anthropic`.
    assert_eq!(
        egress_lane_from_fixture_kind("anthropic").expect("the fixture spelling resolves"),
        EgressLane::AnthropicApi
    );

    // Positive control on the same input through the config-facing
    // resolver: it correctly REJECTS it, which is why the bridge is
    // needed rather than a widened `resolve_egress`.
    assert_eq!(
        resolve_egress("anthropic", None).expect_err("not a kind_str token"),
        LaneError::UnknownEgressKind("anthropic".to_string())
    );

    // Every other provider writes its lane token verbatim.
    for (fixture_kind, expected) in [
        ("openai-compat", EgressLane::OpenaiCompat),
        ("openai-responses", EgressLane::OpenaiResponses),
        ("gemini", EgressLane::Gemini),
        ("bedrock-invoke", EgressLane::BedrockInvoke),
        ("bedrock-converse", EgressLane::BedrockConverse),
    ] {
        assert_eq!(
            egress_lane_from_fixture_kind(fixture_kind).expect("fixture kind resolves"),
            expected,
            "`{fixture_kind}` must resolve to its own lane"
        );
    }
}

#[test]
fn the_fixture_bridge_still_fails_closed() {
    // The bare `bedrock` kind never appears in a fixture (the rig
    // records the shape-split token), so accepting it would invent a
    // shape the capture never stated.
    assert_eq!(
        egress_lane_from_fixture_kind("bedrock").expect_err("no shape stated"),
        LaneError::UnknownEgressKind("bedrock".to_string())
    );
    assert_eq!(
        egress_lane_from_fixture_kind("anthropic-messages").expect_err("invented spelling"),
        LaneError::UnknownEgressKind("anthropic-messages".to_string())
    );
}

#[test]
fn a_fixture_kind_classifies_through_the_shared_equality_rule() {
    // What a consumer holding a FixtureMeta actually does: resolve the
    // egress through the bridge, then apply the same rule `lane_class`
    // applies. Same verdict as the kind_str path for the same lane.
    let egress = egress_lane_from_fixture_kind("anthropic").expect("resolves");
    let ingress = ingress_dialect("anthropic").expect("resolves");

    assert_eq!(
        class_for_dialects(ingress, egress.dialect()),
        LaneClass::Fidelity
    );
    assert_eq!(
        class_for_dialects(ingress, egress.dialect()),
        lane_class("anthropic", "anthropic-api", None).expect("resolves"),
        "the bridge must not produce a different class than the kind_str path"
    );
    assert_eq!(
        class_for_dialects(
            ingress,
            egress_lane_from_fixture_kind("gemini")
                .expect("resolves")
                .dialect()
        ),
        LaneClass::Translation
    );
}

// ---------- the normalizer ----------

#[test]
fn the_system_turn_normalizer_makes_a_length_changed_pair_diff_empty() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // Mirrors the normalize-then-diff contract pinned in json_diff:
    // the lift removes the leading turns, so every later element shifts
    // index and positional pairing collapses. The later system turn
    // stays on the wire and must stay in the ingress side too.
    let ingress = json!({
        "model": "m",
        "messages": [
            {"role": "system", "content": "lifted"},
            {"role": "system", "content": "also lifted"},
            {"role": "user", "content": "one"},
            {"role": "system", "content": "stays"},
            {"role": "assistant", "content": "two"},
            {"role": "user", "content": "three"},
        ],
    });
    let outgoing = json!({
        "model": "m",
        "messages": [
            {"role": "user", "content": "one"},
            {"role": "system", "content": "stays"},
            {"role": "assistant", "content": "two"},
            {"role": "user", "content": "three"},
        ],
    });

    // Positive control: diffed raw, one explained transform reports a
    // divergence at nearly every surviving index.
    let raw = diff_all(&outgoing, &ingress, &[]);
    assert_eq!(raw.len(), 9, "got: {raw:?}");

    let normalized = diff_all(
        &outgoing,
        &normalize_ingress_for_lane(&ANTHROPIC_FIDELITY_LANE, &ingress),
        &[],
    );

    assert!(normalized.is_empty(), "got: {normalized:?}");
}

#[test]
fn the_normalizer_leaves_a_body_without_system_turns_untouched() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let body = json!({"messages": [{"role": "user", "content": "one"}]});

    let normalized = normalize_ingress_for_lane(&ANTHROPIC_FIDELITY_LANE, &body);

    assert_eq!(normalized, body);
}

#[test]
fn the_normalizer_passes_through_a_body_with_no_messages_array() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let body = json!({"model": "m"});

    assert_eq!(
        normalize_ingress_for_lane(&ANTHROPIC_FIDELITY_LANE, &body),
        body
    );
}

#[test]
fn a_normalizer_never_explains_a_divergence() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // The rule the whole two-kind split exists to enforce: a
    // length-changing transform must not answer the post-diff
    // question, or it becomes a per-index whitelist over `.messages`.
    let entry = exceptions_for_lane(&ANTHROPIC_FIDELITY_LANE)[0];
    let divergence = Divergence::new(
        "messages[1]",
        DivergenceKind::Removed,
        None,
        Some(json!({"role": "system", "content": "lifted"})),
    );

    assert!(
        (entry.path_predicate)(divergence.path()),
        "the path predicate does cover the subtree it rewrites"
    );
    assert!(
        !entry.matches(&divergence),
        "a normalizer must never excuse a divergence"
    );
}

// ---------- the billing-block normalizer ----------

#[test]
fn the_billing_normalizer_realigns_a_system_array_the_strip_shrank() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // The billing block is the FIRST system element, so removing it
    // shifts every later block: positional pairing then reports a
    // changed text at each surviving index plus a membership
    // divergence at the tail.
    let ingress = json!({
        "system": [
            {"type": "text", "text": "x-anthropic-billing-header: cc_version=1.2.3;"},
            {"type": "text", "text": "identity line"},
            {"type": "text", "text": "the long prompt"},
        ],
    });
    let outgoing = json!({
        "system": [
            {"type": "text", "text": "identity line"},
            {"type": "text", "text": "the long prompt"},
        ],
    });

    // Positive control: diffed raw, one explained transform reports
    // three divergences over a three-block array.
    let raw = diff_all(&outgoing, &ingress, &[]);
    assert_eq!(raw.len(), 3, "got: {raw:?}");

    let normalized = diff_all(
        &outgoing,
        &normalize_ingress_for_lane(&ANTHROPIC_FIDELITY_LANE, &ingress),
        &[],
    );

    assert!(normalized.is_empty(), "got: {normalized:?}");
}

#[test]
fn the_billing_normalizer_is_marker_keyed_not_position_keyed() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // The production predicates test the block's own text, so a client
    // that sends the billing block SECOND is stripped identically.
    let ingress = json!({
        "system": [
            {"type": "text", "text": "identity line"},
            {"type": "text", "text": "  \n x-anthropic-billing-header: cc_version=1.2.3;"},
        ],
    });

    let normalized = normalize_ingress_for_lane(&ANTHROPIC_FIDELITY_LANE, &ingress);

    assert_eq!(
        normalized["system"],
        json!([{"type": "text", "text": "identity line"}]),
        "leading whitespace before the marker still matches, at any index",
    );
}

#[test]
fn the_billing_normalizer_erases_no_other_system_block() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // The negative that proves the normalizer is billing-SPECIFIC
    // rather than a blanket explanation of system-array shrinkage: a
    // wire body missing a NON-billing block must stay a finding.
    let ingress = json!({
        "system": [
            {"type": "text", "text": "x-anthropic-billing-header: cc_version=1.2.3;"},
            {"type": "text", "text": "identity line"},
            {"type": "text", "text": "the long prompt"},
        ],
    });
    // The identity line is gone from the wire too -- not a transform
    // this entry claims.
    let outgoing = json!({
        "system": [
            {"type": "text", "text": "the long prompt"},
        ],
    });

    let residual = diff_all(
        &outgoing,
        &normalize_ingress_for_lane(&ANTHROPIC_FIDELITY_LANE, &ingress),
        &[],
    );

    assert!(
        !residual.is_empty(),
        "dropping a non-billing block must survive the normalizer as a divergence",
    );

    // A body whose only marker-free blocks shrink is untouched by the
    // rewrite at all.
    let marker_free = json!({
        "system": [
            {"type": "text", "text": "identity line"},
            {"type": "text", "text": "the long prompt"},
        ],
    });
    assert_eq!(
        normalize_ingress_for_lane(&ANTHROPIC_FIDELITY_LANE, &marker_free),
        marker_free,
    );
}

#[test]
fn the_billing_normalizer_leaves_an_all_billing_system_alone() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // A system array that is NOTHING but the billing block collapses
    // to an ABSENT `system` key upstream. That whole-field drop is a
    // shape this entry has never measured, so the rewrite declines it
    // and the divergence keeps surfacing.
    let body = json!({
        "system": [
            {"type": "text", "text": "x-anthropic-billing-header: cc_version=1.2.3;"},
        ],
    });

    assert_eq!(
        normalize_ingress_for_lane(&ANTHROPIC_FIDELITY_LANE, &body),
        body
    );
}

#[test]
fn the_billing_normalizer_passes_through_a_non_array_system() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // A flat-string system rides through: the harness runs over
    // whatever a fixture holds, and a shape mismatch is the diff's
    // finding to report.
    for body in [
        json!({"system": "x-anthropic-billing-header: cc_version=1.2.3;"}),
        json!({"model": "m"}),
    ] {
        assert_eq!(
            normalize_ingress_for_lane(&ANTHROPIC_FIDELITY_LANE, &body),
            body
        );
    }
}

// ---------- the matchers ----------

fn matcher(id: &str) -> &'static Exception {
    exceptions_for_lane(&ANTHROPIC_FIDELITY_LANE)
        .into_iter()
        .find(|entry| entry.id == id)
        .unwrap_or_else(|| panic!("no exception `{id}`"))
}

#[test]
fn the_temperature_clamp_matches_a_client_value_rewritten_to_one_and_nothing_else() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = matcher("thinking-temperature-clamp");
    let clamped = Divergence::new(
        "temperature",
        DivergenceKind::Changed,
        Some(json!(1.0)),
        Some(json!(0.2)),
    );

    assert!(entry.matches(&clamped));

    // Same path, rewritten to a value the clamp never produces.
    assert!(!entry.matches(&Divergence::new(
        "temperature",
        DivergenceKind::Changed,
        Some(json!(0.7)),
        Some(json!(0.2)),
    )));
    // The integer `1`: equal as a number, but the clamp writes a float.
    assert!(!entry.matches(&Divergence::new(
        "temperature",
        DivergenceKind::Changed,
        Some(json!(1)),
        Some(json!(0.2)),
    )));
    // Same path and value, but the client sent none: the clamp never
    // adds a temperature, so this is a finding.
    assert!(!entry.matches(&Divergence::new(
        "temperature",
        DivergenceKind::Added,
        Some(json!(1.0)),
        None,
    )));
    // The client sent `null`, which deserializes to no temperature, so
    // a `1.0` on the wire was invented rather than clamped.
    assert!(!entry.matches(&Divergence::new(
        "temperature",
        DivergenceKind::Changed,
        Some(json!(1.0)),
        Some(Value::Null),
    )));
    // An unrelated path carrying the same shape.
    assert!(!entry.matches(&Divergence::new(
        "top_p",
        DivergenceKind::Changed,
        Some(json!(1.0)),
        Some(json!(0.2)),
    )));
}

#[test]
fn the_model_matcher_matches_a_bracketed_alias_and_nothing_else() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = matcher("model-alias-suffix-resolved");

    assert!(entry.matches(&Divergence::new(
        "model",
        DivergenceKind::Changed,
        Some(json!("claude-opus-4-8")),
        Some(json!("claude-opus-4-8[1m]")),
    )));

    // A different model entirely: a real routing divergence.
    assert!(!entry.matches(&Divergence::new(
        "model",
        DivergenceKind::Changed,
        Some(json!("claude-haiku-4-5")),
        Some(json!("claude-opus-4-8[1m]")),
    )));
    // Suffix on the wrong side: the wire gained the alias marker.
    assert!(!entry.matches(&Divergence::new(
        "model",
        DivergenceKind::Changed,
        Some(json!("claude-opus-4-8[1m]")),
        Some(json!("claude-opus-4-8")),
    )));
    // An empty bracket pair proves no alias relationship.
    assert!(!entry.matches(&Divergence::new(
        "model",
        DivergenceKind::Changed,
        Some(json!("claude-opus-4-8")),
        Some(json!("claude-opus-4-8[]")),
    )));
    // An unrelated path whose values happen to fit the shape.
    assert!(!entry.matches(&Divergence::new(
        "metadata.user_id",
        DivergenceKind::Changed,
        Some(json!("u")),
        Some(json!("u[1m]")),
    )));
}

#[test]
fn the_thinking_matcher_matches_a_dropped_disabled_config_and_nothing_else() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = matcher("disabled-thinking-dropped");

    assert!(entry.matches(&Divergence::new(
        "thinking",
        DivergenceKind::Removed,
        None,
        Some(json!({"type": "disabled"})),
    )));

    // An ACTIVE thinking config vanishing from the wire is a real
    // fidelity loss and must keep surfacing.
    assert!(!entry.matches(&Divergence::new(
        "thinking",
        DivergenceKind::Removed,
        None,
        Some(json!({"type": "enabled", "budget_tokens": 4096})),
    )));
    // routectl ADDING a disabled config is the opposite transform.
    assert!(!entry.matches(&Divergence::new(
        "thinking",
        DivergenceKind::Added,
        Some(json!({"type": "disabled"})),
        None,
    )));
    // An unrelated path carrying the same value shape.
    assert!(!entry.matches(&Divergence::new(
        "output_config",
        DivergenceKind::Removed,
        None,
        Some(json!({"type": "disabled"})),
    )));
}

#[test]
fn the_cache_matcher_matches_an_injected_ephemeral_marker_and_nothing_else() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = matcher("auto-cache-breakpoint-injected");

    // The three slots placement writes: the top-level terminal marker
    // and the front marker on a system block or a custom tool.
    for path in [
        "cache_control",
        "system[1].cache_control",
        "tools[3].cache_control",
    ] {
        assert!(
            entry.matches(&Divergence::new(
                path.to_string(),
                DivergenceKind::Added,
                Some(json!({"type": "ephemeral", "ttl": "5m"})),
                None,
            )),
            "`{path}` is a placement slot"
        );
    }
    // A premium TTL is a shape auto-placement never constructs: only
    // `ephemeral_5m()` is assigned, so `1h` is a caller marker or an
    // unreviewed placement change and must keep surfacing.
    assert!(!entry.matches(&Divergence::new(
        "cache_control",
        DivergenceKind::Added,
        Some(json!({"type": "ephemeral", "ttl": "1h"})),
        None,
    )));
    // Nor is an omitted TTL: `ephemeral_5m()` carries `Some("5m")`, and
    // the field skips serialization only when it is `None`.
    assert!(!entry.matches(&Divergence::new(
        "cache_control",
        DivergenceKind::Added,
        Some(json!({"type": "ephemeral"})),
        None,
    )));

    // A cache-control kind routectl never injects: the type is what
    // carries the precision, so this must keep surfacing.
    assert!(!entry.matches(&Divergence::new(
        "cache_control",
        DivergenceKind::Added,
        Some(json!({"type": "permanent", "ttl": "5m"})),
        None,
    )));
    // Same path, no type at all.
    assert!(!entry.matches(&Divergence::new(
        "cache_control",
        DivergenceKind::Added,
        Some(json!({"ttl": "5m"})),
        None,
    )));
    // routectl REWRITING a caller's marker is a different transform:
    // injection is withheld entirely when the caller supplied one.
    assert!(!entry.matches(&Divergence::new(
        "cache_control",
        DivergenceKind::Changed,
        Some(json!({"type": "ephemeral", "ttl": "5m"})),
        Some(json!({"type": "ephemeral", "ttl": "1h"})),
    )));
    // The wire DROPPING a caller's marker is wire loss, not injection.
    assert!(!entry.matches(&Divergence::new(
        "system[1].cache_control",
        DivergenceKind::Removed,
        None,
        Some(json!({"type": "ephemeral", "ttl": "5m"})),
    )));
    // Paths auto-placement never writes, including the one
    // caller-controlled subtree that can carry the key name.
    for path in [
        "messages[0].content[0].cache_control",
        "tools[0].input_schema.properties.cache_control",
        "system.cache_control",
        "system[].cache_control",
        "cache_control.ttl",
        "metadata.cache_control",
    ] {
        assert!(
            !entry.matches(&Divergence::new(
                path.to_string(),
                DivergenceKind::Added,
                Some(json!({"type": "ephemeral", "ttl": "5m"})),
                None,
            )),
            "`{path}` is not a placement slot"
        );
    }
}

#[test]
fn the_sampling_strip_matches_both_dropped_keys_and_nothing_else() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = matcher("oauth-sampling-stripped");

    // The production strip removes the PAIR, so both keys match. The
    // value is not part of the claim: whatever the caller sent, the
    // seat-driven strip drops it.
    for (path, sent) in [
        ("temperature", json!(1)),
        ("temperature", json!(0.2)),
        ("top_p", json!(0.9)),
    ] {
        assert!(
            entry.matches(&Divergence::new(
                path.to_string(),
                DivergenceKind::Removed,
                None,
                Some(sent.clone()),
            )),
            "`{path}` carrying {sent} is what the strip removes"
        );
    }

    // A sampling key the strip leaves alone: the seat accepts it, so
    // its loss is real.
    assert!(!entry.matches(&Divergence::new(
        "top_k",
        DivergenceKind::Removed,
        None,
        Some(json!(40)),
    )));
    // A REWRITE of the caller's value is not this transform -- the
    // strip removes the key outright.
    assert!(!entry.matches(&Divergence::new(
        "temperature",
        DivergenceKind::Changed,
        Some(json!(1.0)),
        Some(json!(0.2)),
    )));
    // An ADDED temperature is not a removal, whatever its value.
    assert!(!entry.matches(&Divergence::new(
        "temperature",
        DivergenceKind::Added,
        Some(json!(1.0)),
        None,
    )));
    // A nested key that merely ends in one of the two names.
    assert!(!entry.matches(&Divergence::new(
        "provider_extras.temperature",
        DivergenceKind::Removed,
        None,
        Some(json!(0.5)),
    )));
}

#[test]
fn the_tool_rename_matcher_admits_only_the_five_paths_the_producer_walks() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = matcher(MCP_TOOL_RENAME_ID);
    let renamed = |path: &str| {
        Divergence::new(
            path.to_string(),
            DivergenceKind::Changed,
            Some(json!("mcp__Read")),
            Some(json!("Read")),
        )
    };

    for path in [
        "tools[0].name",
        "tool_choice.name",
        "messages[2].content[1].name",
        "messages[2].content[1].tool_name",
        "messages[2].content[1].content[0].tool_name",
    ] {
        assert!(entry.matches(&renamed(path)), "`{path}` is a producer path");
    }

    // Paths the producer does NOT walk, including a `.name` nested
    // deeper than any of the five and the caller-authored subtree a
    // forged key could come from.
    for path in [
        "tools[0].input_schema.properties.name",
        "tools[0].tools[1].name",
        "messages[0].content[0].content[0].content[0].tool_name",
        "messages[0].name",
        "metadata.name",
        "name",
        "tools.name",
        "tools[].name",
        "tool_choice.tool_name",
        "messages[0].content[0].name.name",
    ] {
        assert!(
            !entry.matches(&renamed(path)),
            "`{path}` is outside the producer's walk"
        );
    }
}

#[test]
fn the_tool_rename_matcher_admits_only_the_exact_canonical_relation() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = matcher(MCP_TOOL_RENAME_ID);
    let rename = |wire: &str, ingress: &str| {
        Divergence::new(
            "tools[0].name",
            DivergenceKind::Changed,
            Some(json!(wire)),
            Some(json!(ingress)),
        )
    };

    // The three producer cases that DO produce a divergence: a bare
    // name prefixed, and a single-underscore prefix doubled rather
    // than prefixed again.
    assert!(entry.matches(&rename("mcp__Read", "Read")));
    assert!(entry.matches(&rename("mcp__read_file", "read_file")));
    assert!(entry.matches(&rename("mcp__x", "mcp_x")));

    // Every shape a `starts_with("mcp__")` constraint would have
    // admitted and the producer cannot emit.
    assert!(!entry.matches(&rename("mcp__Bar", "Foo")), "cross-tool");
    assert!(!entry.matches(&rename("mcp__Rea", "Read")), "truncation");
    assert!(
        !entry.matches(&rename("mcp__mcp_x", "mcp_x")),
        "the doubling done wrong"
    );
    assert!(
        !entry.matches(&rename("mcp__Read", "mcp__Write")),
        "an already-prefixed name is left ALONE, so a rewrite of one is not this transform"
    );
    assert!(
        !entry.matches(&rename("mcp__mcp__Read", "mcp__Read")),
        "re-prefixing an already-canonical name is not idempotent"
    );

    // The reverse direction touches the RESPONSE, which this harness
    // never sees, so an un-prefixing on the request is wire loss.
    assert!(!entry.matches(&rename("Read", "mcp__Read")));
    // A name that merely gains the prefix as a SUFFIX or infix.
    assert!(!entry.matches(&rename("Readmcp__", "Read")));
    // The key appearing or vanishing wholesale is a different shape.
    assert!(!entry.matches(&Divergence::new(
        "tools[0].name",
        DivergenceKind::Added,
        Some(json!("mcp__Read")),
        None,
    )));
    assert!(!entry.matches(&Divergence::new(
        "tools[0].name",
        DivergenceKind::Removed,
        None,
        Some(json!("Read")),
    )));
    // A non-string value on either side.
    assert!(!entry.matches(&Divergence::new(
        "tools[0].name",
        DivergenceKind::Changed,
        Some(json!("mcp__Read")),
        Some(json!(["Read"])),
    )));
}

#[test]
fn the_tool_identity_check_reads_injectivity_and_cardinality() {
    let names = |names: &[&str]| json!({"tools": names.iter().map(|n| json!({"name": n})).collect::<Vec<_>>()});

    // POSITIVE CONTROL: the shape the producer actually emits over a
    // mixed prefix set, so the rejections below are the properties and
    // not a check that refuses everything.
    assert_eq!(
        tool_identity_preserved(
            &names(&["Read", "mcp_x", "mcp__Write"]),
            &names(&["mcp__Read", "mcp__x", "mcp__Write"]),
        ),
        Ok(())
    );
    assert_eq!(tool_identity_preserved(&json!({}), &json!({})), Ok(()));

    // A COLLISION: `x` and `mcp_x` both canonicalize onto `mcp__x`, so
    // every individual rename is prefix-valid while tool identity
    // collapsed and the reverse map became ambiguous.
    assert_eq!(
        tool_identity_preserved(&names(&["x", "mcp_x"]), &names(&["mcp__x", "mcp__x"])),
        Err(ToolIdentityError::Collision {
            wire: "mcp__x".to_string(),
            ingress: vec!["mcp_x".to_string(), "x".to_string()],
        })
    );

    // CARDINALITY: the rename is prefix-only and changes no length, so
    // a shorter wire array is a lost declaration.
    assert_eq!(
        tool_identity_preserved(&names(&["Read", "Write"]), &names(&["mcp__Read"])),
        Err(ToolIdentityError::Cardinality {
            ingress: 2,
            wire: 1
        })
    );

    // The SAME name declared twice on both sides is not a collision:
    // one ingress name maps to one wire name, which is injective.
    assert_eq!(
        tool_identity_preserved(
            &names(&["Read", "Read"]),
            &names(&["mcp__Read", "mcp__Read"])
        ),
        Ok(())
    );
}

/// A collision's rendering names the class and the count, never a captured
/// tool name: the names are client-declared and reach a diagnostic's
/// failure lines through this `Display`.
#[test]
fn a_tool_identity_collision_renders_counts_and_no_tool_name() {
    let names = |names: &[&str]| json!({"tools": names.iter().map(|n| json!({"name": n})).collect::<Vec<_>>()});
    let err = tool_identity_preserved(
        &names(&["acme_billing_x", "mcp_acme_billing_x"]),
        &names(&["mcp__acme_billing_x", "mcp__acme_billing_x"]),
    )
    .expect_err("two names collapse onto one wire name");
    assert!(
        format!("{err:?}").contains("acme_billing_x"),
        "control: the error carries the colliding names"
    );

    let rendered = err.to_string();

    assert!(
        !rendered.contains("acme_billing"),
        "a tool name leaked: {rendered}"
    );
    assert!(
        rendered.contains("2 distinct ingress tool names resolve to one wire name"),
        "the class and count survive: {rendered}"
    );
}

// ---------- the per-fixture eligibility gate ----------
/// A minimal fixture carrying only the outgoing headers the gate reads.
/// Bodies are irrelevant here: eligibility is decided before any
/// divergence is looked at.
fn fixture_with_outgoing_headers(headers: &[(&str, &str)]) -> loader::Fixture {
    use crate::common::replay::loader::{FIXTURE_SCHEMA_VERSION, FixtureClient, FixtureMeta};
    loader::Fixture {
        name: "synthetic".to_string(),
        position: None,
        name_form: loader::NameForm::RequestId,
        ingress_request: json!({}),
        ingress_request_headers: Vec::new(),
        outgoing_request: json!({}),
        outgoing_request_headers: headers
            .iter()
            .map(|(n, v)| ((*n).to_string(), (*v).to_string()))
            .collect(),
        upstream_response_bytes: Vec::new(),
        upstream_response_headers: Vec::new(),
        egress_response_bytes: Vec::new(),
        egress_response_headers: Vec::new(),
        meta: FixtureMeta {
            schema_version: FIXTURE_SCHEMA_VERSION,
            provider_kind: "anthropic".to_string(),
            lane: String::new(),
            ingress_kind: "anthropic".to_string(),
            case_id: "synthetic".to_string(),
            config_sha: String::new(),
            wire_pattern: String::new(),
            config_variant: String::new(),
            client_config_sha: String::new(),
            client: FixtureClient::default(),
            stream: false,
            model: None,
            routectl_version: None,
        },
    }
}

#[test]
fn the_sampling_entry_is_eligible_only_for_a_bearer_credential_capture() {
    let entry = matcher("oauth-sampling-stripped");

    // The committed capture's shape: the scrub keeps the scheme.
    assert!(entry.eligible_for(&fixture_with_outgoing_headers(&[
        ("anthropic-version", "2023-06-01"),
        ("authorization", "Bearer [REDACTED]"),
    ])));
    // Case-insensitive on both the name and the scheme, per RFC 7235.
    assert!(entry.eligible_for(&fixture_with_outgoing_headers(&[(
        "Authorization",
        "bEaReR [REDACTED]"
    )])));

    // An api-key egress: the OAuth-only strip could not have run.
    assert!(!entry.eligible_for(&fixture_with_outgoing_headers(&[
        ("anthropic-version", "2023-06-01"),
        ("x-api-key", "[REDACTED]"),
    ])));
    // No outgoing headers at all.
    assert!(!entry.eligible_for(&fixture_with_outgoing_headers(&[])));
    // A different scheme whose value merely mentions the word.
    assert!(!entry.eligible_for(&fixture_with_outgoing_headers(&[(
        "authorization",
        "Basic bearer-looking-value"
    )])));
    // The scheme as the whole value, with no credential after it: not
    // the `Bearer <token>` shape a capture presents.
    assert!(!entry.eligible_for(&fixture_with_outgoing_headers(&[(
        "authorization",
        "Bearer"
    )])));
    // The ingress credential says nothing about what routectl re-signed
    // the request with, so it must not satisfy the gate.
    let ingress_only = loader::Fixture {
        ingress_request_headers: vec![(
            "authorization".to_string(),
            "Bearer [REDACTED]".to_string(),
        )],
        ..fixture_with_outgoing_headers(&[("x-api-key", "[REDACTED]")])
    };
    assert!(!entry.eligible_for(&ingress_only));
}

/// The entries that carry a per-fixture gate, and the only ones allowed
/// to. Two run on the OAuth cloak lane alone, so a capture on any other
/// credential must leave the shape they would have produced
/// unexplained; the thinking clamp runs only under an active wire
/// thinking type, which an empty outgoing body does not carry.
const GATED_ENTRY_IDS: [&str; 3] = [
    "oauth-sampling-stripped",
    MCP_TOOL_RENAME_ID,
    "thinking-temperature-clamp",
];

fn fixture_with_outgoing_body(outgoing: Value) -> loader::Fixture {
    loader::Fixture {
        outgoing_request: outgoing,
        ..fixture_with_outgoing_headers(&[])
    }
}

#[test]
fn the_temperature_clamp_is_eligible_only_under_an_active_wire_thinking_type() {
    let entry = matcher("thinking-temperature-clamp");
    for thinking_type in ["enabled", "adaptive"] {
        let active = fixture_with_outgoing_body(json!({"thinking": {"type": thinking_type}}));
        assert!(
            entry.eligible_for(&active),
            "row `{thinking_type}` must be eligible"
        );
    }
    for (row, outgoing) in [
        ("absent", json!({"model": "m"})),
        ("disabled", json!({"thinking": {"type": "disabled"}})),
        (
            "between_tools",
            json!({"thinking": {"type": "between_tools"}}),
        ),
        ("non-string type", json!({"thinking": {"type": 1}})),
        ("not an object", json!({"thinking": "enabled"})),
    ] {
        let inactive = fixture_with_outgoing_body(outgoing);
        assert!(
            !entry.eligible_for(&inactive),
            "row `{row}` must not be eligible"
        );
    }
}

#[test]
fn the_temperature_clamp_gate_reads_the_wire_body_not_the_ingress() {
    let entry = matcher("thinking-temperature-clamp");
    let ingress_only = loader::Fixture {
        ingress_request: json!({"thinking": {"type": "enabled"}}),
        ..fixture_with_outgoing_body(json!({"thinking": {"type": "disabled"}}))
    };
    let wire_only = loader::Fixture {
        ingress_request: json!({"thinking": {"type": "disabled"}}),
        ..fixture_with_outgoing_body(json!({"thinking": {"type": "enabled"}}))
    };

    assert!(!entry.eligible_for(&ingress_only));
    assert!(entry.eligible_for(&wire_only));
}

#[test]
fn an_ungated_entry_is_eligible_for_every_fixture_on_its_lane() {
    // The default the other entries rely on: no `applies_to` hook
    // means the lane key alone decides, which is the behavior they were
    // measured under. The billing strip specifically: its production
    // call is on the always-run normalize path, so an api-key capture
    // must stay adjudicable.
    let api_key = fixture_with_outgoing_headers(&[("x-api-key", "[REDACTED]")]);
    for entry in exceptions_for_lane(&ANTHROPIC_FIDELITY_LANE)
        .into_iter()
        .filter(|e| !GATED_ENTRY_IDS.contains(&e.id))
    {
        assert!(
            entry.applies_to.is_none(),
            "`{}` gained a fixture gate; the table's gating is asserted here so a \
             new gate is a review moment",
            entry.id
        );
        assert!(entry.eligible_for(&api_key), "`{}`", entry.id);
    }

    // Paired positive: every id named above really IS gated, so the
    // exclusion list is not quietly covering an ungated entry.
    for id in GATED_ENTRY_IDS {
        assert!(
            matcher(id).applies_to.is_some(),
            "`{id}` is exempted from the ungated assertion but carries no gate",
        );
        assert!(!matcher(id).eligible_for(&api_key), "`{id}`");
    }
}

#[test]
fn only_matchers_carry_a_fixture_gate() {
    // The normalizer seam takes a BODY, not a fixture, so a gate
    // declared on a normalizer would be silently ignored -- an
    // exception that reads as scoped while applying to everything.
    for entry in all_exceptions() {
        assert!(
            entry.applies_to.is_none() || entry.kind() == ExceptionKind::Matcher,
            "`{}` is a normalizer carrying an `applies_to` gate that nothing consults",
            entry.id,
        );
    }
}

#[test]
fn the_cardinality_bound_stops_explaining_past_its_limit() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = matcher("auto-cache-breakpoint-injected");
    let marker = |path: &str| {
        Divergence::new(
            path.to_string(),
            DivergenceKind::Added,
            Some(json!({"type": "ephemeral", "ttl": "5m"})),
            None,
        )
    };
    assert_eq!(entry.max_per_fixture, Some(2));

    // POSITIVE CONTROL: the two production slots are explained and
    // counted, so the third's rejection is the bound and not the shape.
    let before = entry.matched_count();
    let two = vec![marker("cache_control"), marker("system[0].cache_control")];
    assert!(unexplained(&ANTHROPIC_FIDELITY_LANE, &two).is_empty());
    assert_eq!(entry.matched_count() - before, 2);

    let before = entry.matched_count();
    let three = vec![
        marker("cache_control"),
        marker("system[0].cache_control"),
        marker("system[1].cache_control"),
    ];

    let residual = unexplained(&ANTHROPIC_FIDELITY_LANE, &three);

    assert_eq!(residual.len(), 1, "got: {residual:?}");
    assert_eq!(
        entry.matched_count() - before,
        2,
        "a match past the bound must not inflate the counter",
    );
}

// ---------- counters and adjudication ----------

#[test]
fn a_match_increments_the_entrys_own_counter() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = matcher("thinking-temperature-clamp");
    let before = entry.matched_count();

    assert!(entry.matches(&Divergence::new(
        "temperature",
        DivergenceKind::Changed,
        Some(json!(1.0)),
        Some(json!(0.2)),
    )));

    assert!(
        entry.matched_count() > before,
        "a matched divergence must be counted so a zero-match entry is detectable"
    );
}

#[test]
fn a_non_match_leaves_the_counter_alone() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = matcher("disabled-thinking-dropped");
    let before = entry.matched_count();

    assert!(!entry.matches(&Divergence::new(
        "max_tokens",
        DivergenceKind::Changed,
        Some(json!(1)),
        Some(json!(2)),
    )));

    assert_eq!(entry.matched_count(), before);
}

#[test]
fn a_zero_match_gate_must_read_the_delta_not_the_global_counter() {
    // The counters are process-global statics shared by every test in
    // this binary, so a consumer that reads `matched_count()` directly
    // sees hits some other walk contributed. This demonstrates the
    // discipline the module docs require: snapshot, walk, subtract.
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = matcher("model-alias-suffix-resolved");
    let unrelated = vec![Divergence::new(
        "max_tokens",
        DivergenceKind::Changed,
        Some(json!(1024)),
        Some(json!(4096)),
    )];

    let before = entry.matched_count();
    let _ = unexplained(&ANTHROPIC_FIDELITY_LANE, &unrelated);
    let delta = entry.matched_count() - before;

    assert_eq!(
        delta, 0,
        "this walk exercised nothing for this entry, so its DELTA is zero \
         regardless of what earlier tests left on the global counter"
    );

    // Positive control: a walk that DOES exercise the entry moves the
    // delta, so the zero above is a real signal and not a constant.
    let matching = vec![Divergence::new(
        "model",
        DivergenceKind::Changed,
        Some(json!("claude-opus-4-8")),
        Some(json!("claude-opus-4-8[1m]")),
    )];

    let before = entry.matched_count();
    let residual = unexplained(&ANTHROPIC_FIDELITY_LANE, &matching);

    assert!(residual.is_empty(), "got: {residual:?}");
    assert_eq!(entry.matched_count() - before, 1);
}

#[test]
fn unexplained_keeps_only_the_divergences_no_exception_covers() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let explained = Divergence::new(
        "temperature",
        DivergenceKind::Changed,
        Some(json!(1.0)),
        Some(json!(0.2)),
    );
    let real_loss = Divergence::new(
        "max_tokens",
        DivergenceKind::Changed,
        Some(json!(1024)),
        Some(json!(4096)),
    );
    let divergences = vec![explained, real_loss.clone()];

    let residual = unexplained(&ANTHROPIC_FIDELITY_LANE, &divergences);

    assert_eq!(residual, vec![&real_loss], "got: {residual:?}");
}

#[test]
fn a_lane_with_no_registered_exceptions_explains_nothing() {
    let _guard = COUNTER_DELTA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // Positive control for the lane keying: the same divergence the
    // anthropic lane explains is unexplained on a lane that never
    // claimed the transform.
    let gemini_lane = LaneKey {
        ingress: "anthropic",
        egress: "gemini",
    };
    let divergences = vec![Divergence::new(
        "temperature",
        DivergenceKind::Changed,
        Some(json!(1.0)),
        Some(json!(0.2)),
    )];

    assert!(exceptions_for_lane(&gemini_lane).is_empty());
    assert_eq!(unexplained(&gemini_lane, &divergences).len(), 1);
    assert!(unexplained(&ANTHROPIC_FIDELITY_LANE, &divergences).is_empty());
}
