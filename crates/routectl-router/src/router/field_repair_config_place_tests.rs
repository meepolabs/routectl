// Which place of the finished body a refused name is, when the config set it,
// and what happens when several config values are refused in one request.
// An `include!`d FRAGMENT of `field_repair_config_value_tests.rs`, inside its
// `config_value` module, sharing its formats, seat and readers.

fn outcomes(router: &Router) -> Vec<FieldRepairOutcome> {
    router
        .wire_check_snapshot()
        .findings
        .iter()
        .filter_map(|finding| finding.field_repair_outcome)
        .collect()
}

/// A name that fits a config setting and another place of the body is laid to
/// neither: the provider's error, nothing removed and nothing learned. The same
/// config and name without the second place are repaired.
#[tokio::test]
async fn a_name_that_fits_another_place_too_changes_nothing() {
    let rows = [
        ("two settings", "\"zz.a\" = 1, zz = { a = 2 }", json!({}), 1),
        (
            "literal, client nested",
            "\"zz.a\" = 1",
            json!({"zz": {"a": 2}}),
            1,
        ),
        (
            "nested, client literal",
            "zz = { a = 1 }",
            json!({"zz.a": 2}),
            1,
        ),
        ("nested, client list", "\"zz.0\" = 1", json!({"zz": [2]}), 1),
        ("literal alone", "\"zz.a\" = 1", json!({"zz": {"b": 2}}), 2),
        ("nested alone", "zz = { a = 1 }", json!({"zz": {"b": 2}}), 2),
    ];
    for format in [CHAT, MESSAGES] {
        for (name, config, own, calls) in rows.clone() {
            let refused = if config.contains("zz.0") {
                "zz.0"
            } else {
                "zz.a"
            };
            let seen = AtomicUsize::new(0);
            let seat = Refusing::new(format, move |_| {
                (seen.fetch_add(1, Ordering::SeqCst) == 0 || calls == 1)
                    .then(|| field_refused(format.egress, refused))
            });
            let router = router_of(format, config, &seat);

            let done = turn(&router, request(format.client, &own), false).await;

            let name = format!("{} {name}", format.name);
            assert_eq!(seat.calls(), calls, "{name}");
            assert_eq!(done.served, calls == 2, "{name}");
            if calls == 1 {
                assert!(done.learned().is_empty(), "{name}");
                assert_eq!(done.lines(), [], "{name}");
            }
        }
    }
}

/// The same for a member of a client's message, which is removed and remembered
/// when the config sets nothing under its name.
#[tokio::test]
async fn an_ambiguous_name_leaves_a_clients_message_member() {
    const NAME: &str = "messages.0.zz_note";
    for (config, calls) in [("", 2), ("\"messages.0.zz_note\" = 1", 1)] {
        let seat = Refusing::new(CHAT, |body| {
            body["messages"][0]
                .get("zz_note")
                .map(|_| field_refused(CHAT.egress, NAME))
        });
        let router = router_of(CHAT, config, &seat);
        let mut req = request(CHAT.client, &json!({}));
        Arc::make_mut(&mut req.messages)[0]
            .extras
            .insert("zz_note".into(), json!("n"));
        let wire = req.routectl_internal.ingress_wire.as_mut().expect("a wire");
        let mut client: Value = serde_json::from_slice(&wire.bytes).expect("json");
        client["messages"][0]["zz_note"] = json!("n");
        wire.bytes = serde_json::to_vec(&client).expect("serialize").into();

        let done = turn(&router, req, false).await;

        assert_eq!(seat.calls(), calls, "{config}");
        assert_eq!(done.served, calls == 2, "{config}");
        assert_eq!(done.learned().len(), calls - 1, "{config}");
    }
}

/// A name with an index-like key means exactly that place. Its setting is undone
/// and never remembered, since the learned name would leave the key out; the
/// sibling the shorter name belongs to stays, and is remembered under it when it
/// is the one refused.
#[tokio::test]
async fn an_index_like_key_is_undone_at_exactly_its_place() {
    let config = "zz_map = { \"0\" = { a = 1 }, a = 2 }";
    for format in [CHAT, MESSAGES] {
        for client in CLIENTS {
            for stream in [false, true] {
                let name = format!("{} {client:?} {stream}", format.name);
                let seat = refusing_field(format, "zz_map.0.a");
                let router = router_of(format, config, &seat);

                let first = turn(&router, request(client, &json!({})), stream).await;
                let second = turn(&router, request(client, &json!({})), stream).await;

                assert!(first.served && second.served, "{name}");
                assert_eq!(
                    seat.sent_at("zz_map.0.a"),
                    [Some(json!(1)), None, Some(json!(1)), None],
                    "{name}"
                );
                assert_eq!(seat.sent_at("zz_map.a"), vec![Some(json!(2)); 4], "{name}");
                assert!(first.learned().is_empty(), "{name}");
                assert_eq!(
                    first.lines(),
                    line("zz_map.0.a", "undone_not_remembered", false),
                    "{name}"
                );
            }
            let seat = refusing_field(format, "zz_map.a");
            let router = router_of(format, config, &seat);

            let done = turn(&router, request(client, &json!({})), false).await;

            assert_eq!(done.learned(), [key("zz_map.a")], "{client:?}");
            assert_eq!(
                seat.sent_at("zz_map.0.a"),
                vec![Some(json!(1)); 2],
                "{client:?}"
            );
        }
    }
}

/// The refusal of a client's own member never costs the config a setting whose
/// path is the same but for an index-like key.
#[tokio::test]
async fn a_clients_refused_member_leaves_the_config_alone() {
    for format in [CHAT, MESSAGES] {
        let seat = refusing_field(format, "zz_map.0.a");
        let router = router_of(format, "zz_map = { a = 2 }", &seat);
        let own = json!({"zz_map": {"0": {"a": 1}}});

        let done = turn(&router, request(format.client, &own), false).await;

        assert!(!done.served, "{}", format.name);
        assert_eq!(
            seat.sent_at("zz_map.a"),
            [Some(json!(2))],
            "{}",
            format.name
        );
        assert!(
            done.learned().is_empty() && done.lines().is_empty(),
            "{}",
            format.name
        );
    }
}

/// Every refused config value of a request is answered, whatever each refusal is
/// about and in whatever order they come, and each counts as repaired once the
/// request is served.
#[tokio::test]
async fn several_refused_settings_are_each_answered() {
    for format in [CHAT, RESPONSES] {
        for client in CLIENTS {
            for stream in [false, true] {
                for (first, second) in [(true, true), (true, false), (false, true)] {
                    let name = format!("{} {client:?} {stream} {first} {second}", format.name);
                    let refusals = [("service_tier", first), ("prompt_cache_key", second)];
                    let seat = Refusing::new(format, move |body| {
                        refusals.iter().find_map(|&(path, value_alone)| {
                            at(body, path)?;
                            Some(if value_alone {
                                value_refused(format.egress, path)
                            } else {
                                field_refused(format.egress, path)
                            })
                        })
                    });
                    let extras = "service_tier = \"SECRETVAL\", prompt_cache_key = \"SECRETVAL\"";
                    let router = router_of(format, extras, &seat);

                    let done = turn(&router, request(client, &json!({})), stream).await;

                    assert!(done.served, "{name}");
                    assert_eq!(seat.calls(), 3, "{name}");
                    let taught: Vec<_> = refusals
                        .iter()
                        .filter(|(_, value_alone)| !value_alone)
                        .map(|(path, _)| key(path))
                        .collect();
                    assert_eq!(done.learned(), taught, "{name}");
                    assert_eq!(done.lines().len(), 2, "{name}");
                    assert_eq!(
                        outcomes(&router),
                        vec![FieldRepairOutcome::Repaired; 2],
                        "{name}"
                    );

                    let next = turn(&router, request(client, &json!({})), stream).await;
                    assert!(next.served, "{name}: next");
                    assert_eq!(seat.calls(), 6 - taught.len(), "{name}: next");
                }
            }
        }
    }
}

/// An undo puts the client's own value back; refused as well, that value is the
/// client's, so nothing is undone a second time and neither refusal is repaired.
#[tokio::test]
async fn an_undone_setting_is_not_undone_again() {
    for format in [CHAT, RESPONSES] {
        for client in CLIENTS {
            for own in ["c", SECRET] {
                let name = format!("{} {client:?} {own}", format.name);
                let seat = Refusing::new(format, move |body| {
                    at(body, "service_tier").map(|_| value_refused(format.egress, "service_tier"))
                });
                let router = router_of(format, "service_tier = \"SECRETVAL\"", &seat);

                let done = turn(
                    &router,
                    request(client, &json!({"service_tier": own})),
                    false,
                )
                .await;

                let is_replaced = own != SECRET;
                // Responses takes a tier from a client of any format, Chat from its
                // own only.
                let sends_own = client == format.client || format.name == RESPONSES.name;
                let calls = if is_replaced { 2 } else { 1 };
                assert_eq!(seat.calls(), calls, "{name}");
                assert_eq!(done.served, is_replaced && !sends_own, "{name}");
                let outcome = if done.served {
                    FieldRepairOutcome::Repaired
                } else {
                    FieldRepairOutcome::Unrepaired
                };
                let refusals = if done.served { 1 } else { calls };
                assert_eq!(outcomes(&router), vec![outcome; refusals], "{name}");
                assert_eq!(done.lines().len(), usize::from(is_replaced), "{name}");
            }
        }
    }
}

/// The request's allowance bounds the undos: five refused settings are served,
/// with a sixth the refusal is the client's error and none counts as repaired.
#[tokio::test]
async fn the_shared_allowance_bounds_the_undos() {
    const ALLOWED: usize = crate::router::repair_budget::REPAIRS_PER_REQUEST as usize;
    for refused in [ALLOWED, ALLOWED + 1] {
        for client in CLIENTS {
            let seat = Refusing::new(CHAT, move |body| {
                (0..refused)
                    .map(|idx| format!("zz_{idx}"))
                    .find(|path| at(body, path).is_some())
                    .map(|path| value_refused(CHAT.egress, &path))
            });
            let extras: Vec<_> = (0..refused).map(|idx| format!("zz_{idx} = 1")).collect();
            let router = router_of(CHAT, &extras.join(", "), &seat);

            let done = turn(&router, request(client, &json!({})), false).await;

            assert_eq!(done.served, refused == ALLOWED, "{refused} {client:?}");
            assert_eq!(seat.calls(), ALLOWED + 1, "{refused} {client:?}");
            let expected = if done.served {
                FieldRepairOutcome::Repaired
            } else {
                FieldRepairOutcome::Unrepaired
            };
            assert_eq!(
                outcomes(&router),
                vec![expected; refused],
                "{refused} {client:?}"
            );
        }
    }
}

/// The code that refuses the field beside words about its value gets one answer,
/// whoever set the value: the field is left out and the refusal remembered.
#[tokio::test]
async fn a_self_contradicting_refusal_is_answered_alike_for_config_and_client() {
    for (config, own) in [
        ("service_tier = \"fast\"", json!({})),
        (
            "service_tier = \"fast\"",
            json!({"service_tier": "default"}),
        ),
        ("", json!({"service_tier": "fast"})),
    ] {
        let seat = Refusing::new(CHAT, |body| {
            (at(body, "service_tier")? == "fast").then(|| {
                let message = "Only 'default' is supported for 'service_tier'.";
                openai_error(message, "service_tier", "unsupported_parameter")
            })
        });
        let router = router_of(CHAT, config, &seat);

        let done = turn(&router, request(CHAT.client, &own), false).await;

        assert!(done.served, "{config} {own}");
        assert_eq!(
            seat.sent_at("service_tier"),
            [Some(json!("fast")), None],
            "{config} {own}"
        );
        assert_eq!(done.learned(), [key("service_tier")], "{config} {own}");
    }
}

/// Where routectl repairs no effort level, a refused one is taken back like any
/// other value and not remembered.
#[tokio::test]
async fn an_effort_level_is_only_undone_where_no_level_is_repaired() {
    let mantle = Format {
        name: "messages mantle",
        toml: "format = \"anthropic-messages\"\n\
               cloud = { name = \"aws\", region = \"us-east-1\" }\n\
               credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n",
        ..MESSAGES
    };
    for (format, path, extras) in [
        (
            mantle,
            "output_config.effort",
            "output_config = { effort = \"xhigh\" }",
        ),
        (CHAT, "reasoning_effort", "reasoning_effort = \"xhigh\""),
        (
            CHAT_MANTLE,
            "reasoning_effort",
            "reasoning_effort = \"xhigh\"",
        ),
    ] {
        let seat = Refusing::new(format, move |body| {
            (at(body, path)? == "xhigh").then(|| match format.egress {
                Egress::Anthropic => {
                    anthropic_rejection(&format!("{path}: Input should be 'high'"))
                }
                _ => value_refused(format.egress, path),
            })
        });
        let router = router_of(format, extras, &seat);

        let done = turn(&router, request(format.client, &json!({})), false).await;

        assert!(done.served, "{}", format.name);
        assert_eq!(
            seat.sent_at(path),
            [Some(json!("xhigh")), None],
            "{}",
            format.name
        );
        assert!(done.learned().is_empty(), "{}", format.name);
        assert_eq!(
            done.lines(),
            line(path, "undone_not_remembered", false),
            "{}",
            format.name
        );
    }
}

/// A stored nested name shows as removed only where every model of its lane sends
/// the setting: read with the provider, pool and overlay rules of a request.
#[tokio::test]
async fn a_stored_nested_name_shows_as_removed_only_where_the_lane_sends_it() {
    const ON_ENTRY: &str = "payload_extras = { zz_map = { a = 1 } }\n";
    let model = |nickname: &str, provider: &str, extras: &str| {
        format!(
            "\n[models.{nickname}]\nprovider = \"{provider}\"\n\
             upstream = \"{UNPROFILED_MODEL}\"\n{extras}"
        )
    };
    let pool = "\n[pools.seats]\nmembers = [\"p0\"]\n";
    let rows = [
        ("the entry", ON_ENTRY, model("m0", "p0", ""), true),
        ("its model", "", model("m0", "p0", ON_ENTRY), true),
        (
            "a pooled model",
            "",
            format!("{pool}{}", model("m0", "seats", ON_ENTRY)),
            true,
        ),
        (
            "a model of another provider",
            "",
            model("m0", "p0", "") + &model("m1", "elsewhere", ON_ENTRY),
            false,
        ),
        (
            "its own model, beside another provider's without it",
            "",
            model("m0", "p0", ON_ENTRY) + &model("m1", "elsewhere", ""),
            true,
        ),
        (
            "one of two models",
            "",
            model("m0", "p0", "") + &model("m1", "p0", ON_ENTRY),
            false,
        ),
        (
            "an entry its model replaces",
            ON_ENTRY,
            model("m0", "p0", "payload_extras = { zz_map = \"off\" }\n"),
            false,
        ),
    ];
    for (name, extras, models, is_removed) in rows {
        let seat = Refusing::new(CHAT, |_| None);
        let router = router_over(CHAT.toml, &models, extras, None, &[&seat]);
        crate::plant_acting_field_verdict_for_tests(&router, CHAT.lane, "zz_map.a", 1);

        let rows = router.field_verdict_status();
        let (_, effect) = router.shown_refusal_for_tests(CHAT.lane, &key("zz_map.a"));

        assert_eq!(rows[0].transform_class.is_some(), is_removed, "{name}");
        assert_eq!(effect, is_removed.then_some("removed"), "{name}");
    }
}

/// Pre-flight looks up only the settings a request still sends under the name they
/// are stored by: not one taken off it or given back to the client, a canonical
/// field, or a key with a dot.
#[test]
fn only_settings_still_sent_under_their_stored_name_are_looked_up() {
    let mut req = request(From::OpenaiIngress, &json!({}));
    let config =
        json!({"zz_map": {"a": 1, "b": 2}, "zz_gone": 1, "zz_own": 1, "zz.c": 1, "seed": 7});
    req.provider_extras = Some(json!({"zz_map": {"b": 2}, "zz_own": 2, "zz.c": 1, "seed": 7}));
    req.routectl_internal.operator_payload_extras = Some(Arc::new(config));

    let mut paths = crate::router::config_value::dotted_paths(&req);
    paths.sort_unstable();

    assert_eq!(paths, ["zz_map", "zz_map.b"]);
}

/// A repair that finds nothing to rewrite in the config's layer leaves the layer
/// shared instead of copying it.
#[test]
fn a_level_the_config_does_not_hold_leaves_its_layer_shared() {
    let layer = Arc::new(json!({"zz_top": 1, "output_config": {"effort": "low"}}));
    let mut req = request(
        From::AnthropicIngress,
        &json!({"output_config": {"effort": "xhigh"}}),
    );
    req.routectl_internal.operator_payload_extras = Some(Arc::clone(&layer));

    crate::router::field_repair::effort::write_effort(&mut req, "xhigh", "high");

    let kept = req.routectl_internal.operator_payload_extras.as_ref();
    assert!(Arc::ptr_eq(kept.expect("a layer"), &layer));
    assert_eq!(
        req.provider_extras.expect("extras")["output_config"]["effort"],
        "high"
    );
}

/// A name whose index-like key only the config sets is not the effort level the
/// table knows: the config's is undone at its place, the client's or the config's
/// accepted level stays, and nothing is remembered. A client's own pair is
/// answered as one without any config value always was.
#[tokio::test]
async fn an_index_like_key_beside_an_effort_level_leaves_the_level() {
    const NAME: &str = "output_config.0.effort";
    let nested = "\"0\" = { effort = \"xhigh\" }";
    let both = format!("output_config = {{ effort = \"xhigh\", {nested} }}");
    let one = format!("output_config = {{ {nested} }}");
    for format in [MESSAGES, INVOKE] {
        for (case, config, own_level, own_pair) in [
            ("config's pair", both.as_str(), false, false),
            ("client's level", one.as_str(), true, false),
            ("client's pair", "", true, true),
        ] {
            let name = format!("{} {case}", format.name);
            let seat = Refusing::new(format, |body| {
                at(body, NAME).map(|_| {
                    anthropic_rejection(&format!(
                        "{NAME}: Input should be 'low', 'medium' or 'high'"
                    ))
                })
            });
            let router = router_of(format, config, &seat);
            let mut own = json!({"thinking": {"type": "adaptive"}});
            if own_level {
                own["output_config"] = json!({"effort": "xhigh"});
            }
            if own_pair {
                own["output_config"]["0"] = json!({"effort": "xhigh"});
            }

            for request_no in 1..=2 {
                let mut req = request(format.client, &own);
                let extras = req.provider_extras.as_mut().and_then(Value::as_object_mut);
                extras.expect("extras").remove("thinking");
                req.routectl_internal.anthropic_thinking = native_thinking(own["thinking"].clone());
                let done = turn(&router, req, false).await;

                assert_eq!(done.served, !own_pair, "{name} {request_no}");
                assert_eq!(seat.calls(), request_no * 2, "{name} {request_no}");
                assert!(done.learned().is_empty(), "{name} {request_no}");
                if !own_pair && request_no == 1 {
                    assert_eq!(
                        done.lines(),
                        line(NAME, "undone_not_remembered", false),
                        "{name}"
                    );
                }
            }
            let retried = if own_pair { "high" } else { "xhigh" };
            let levels = ["xhigh", retried, "xhigh", retried].map(|level| Some(json!(level)));
            assert_eq!(seat.sent_at("output_config.effort"), levels, "{name}");
        }
    }
}

/// Responses takes its level from `reasoning.effort` alone, so the refusal of an
/// `output_config.effort` the config set there leaves the client's level.
#[tokio::test]
async fn a_refused_config_level_responses_does_not_read_leaves_the_clients() {
    let seat = Refusing::new(RESPONSES, |body| {
        at(body, "output_config.effort").map(|_| {
            let message = "Unsupported value: 'max' is not supported with the 'gpt-5.6-terra' \
                           model. Supported values are: 'low', 'medium', and 'high'.";
            openai_error(message, "output_config.effort", "unsupported_value")
        })
    });
    let router = router_of(RESPONSES, "output_config = { effort = \"max\" }", &seat);
    let mut req = request(RESPONSES.client, &json!({"reasoning": {"effort": "max"}}));
    req.reasoning = Some(ReasoningConfig {
        effort: Some("max".into()),
        ..Default::default()
    });

    let done = turn(&router, req, false).await;

    assert!(done.served);
    assert_eq!(
        seat.sent_at("reasoning.effort"),
        vec![Some(json!("max")); 2]
    );
    assert_eq!(
        seat.sent_at("output_config.effort"),
        [Some(json!("max")), None]
    );
    assert!(done.learned().is_empty());
}

/// A refusal that uses the name of a second output limit the config set, but
/// repeats the number of the client's limit, is about the client's: that one is
/// raised and no line lays the refusal to the config.
#[tokio::test]
async fn a_refusal_of_the_real_output_limit_is_not_laid_to_the_configs_second_one() {
    let seat = Refusing::new(CHAT, |body| {
        (body["max_tokens"].as_u64()? < 16).then(|| {
            let message = "Invalid 'max_output_tokens': integer below minimum value. Expected a \
                           value >= 16, but got 1 instead.";
            openai_error(message, "max_output_tokens", "integer_below_min_value")
        })
    });
    let router = router_of(CHAT, "max_output_tokens = 4096", &seat);
    let mut req = request(CHAT.client, &json!({}));
    req.max_tokens = Some(1);

    let done = turn(&router, req, false).await;

    assert!(done.served);
    assert_eq!(
        seat.sent_at("max_tokens"),
        [Some(json!(1)), Some(json!(16))]
    );
    assert_eq!(
        seat.sent_at("max_output_tokens"),
        vec![Some(json!(4096)); 2]
    );
    assert_eq!(done.lines(), []);
}

/// Responses sends only the client's output limit, so its refusal is answered as
/// the client's though the config names the same number under the same name.
#[tokio::test]
async fn a_low_limit_on_responses_is_raised_beside_the_same_config_limit() {
    for client in CLIENTS {
        for config in ["", "max_output_tokens = 1", "max_output_tokens = 4096"] {
            let seat = Refusing::new(RESPONSES, |body| {
                (body["max_output_tokens"].as_u64()? < 16).then(|| {
                    let message = "Invalid 'max_output_tokens': integer below minimum value. \
                                   Expected a value >= 16, but got 1 instead.";
                    openai_error(message, "max_output_tokens", "integer_below_min_value")
                })
            });
            let router = router_of(RESPONSES, config, &seat);
            let mut req = request(client, &json!({}));
            req.max_tokens = Some(1);

            let done = turn(&router, req, false).await;

            assert!(done.served, "{client:?} {config}");
            assert_eq!(
                seat.sent_at("max_output_tokens"),
                [Some(json!(1)), Some(json!(16))],
                "{client:?} {config}"
            );
        }
    }
}

/// A level the client sent on Responses is replaced and remembered though the
/// config names the same one, which that format does not take from the config.
#[tokio::test]
async fn a_clients_level_on_responses_is_repaired_beside_the_same_config_level() {
    let seat = Refusing::new(RESPONSES, |body| {
        (at(body, "reasoning.effort")? == "max").then(|| {
            let message = "Unsupported value: 'max' is not supported with the 'gpt-5.6-terra' \
                           model. Supported values are: 'low', 'medium', and 'high'.";
            openai_error(message, "reasoning.effort", "unsupported_value")
        })
    });
    let router = router_of(RESPONSES, "reasoning = { effort = \"max\" }", &seat);
    let mut req = request(RESPONSES.client, &json!({"reasoning": {"effort": "max"}}));
    req.reasoning = Some(ReasoningConfig {
        effort: Some("max".into()),
        ..Default::default()
    });

    let done = turn(&router, req, false).await;

    assert!(done.served);
    let sent = ["max", "high"].map(|level| Some(json!(level)));
    assert_eq!(seat.sent_at("reasoning.effort"), sent);
    assert_eq!(done.learned(), [key("output_config.effort.max")]);
    assert_eq!(done.lines(), []);
}
