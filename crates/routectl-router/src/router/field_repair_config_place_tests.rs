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

/// A list of the config replaces the client's whole, so a refused entry of it
/// takes back the whole list on each request, whatever the refusal says of the
/// entry, and nothing is remembered. What stands beside the list stays.
#[tokio::test]
async fn a_refused_entry_takes_back_the_whole_list_and_teaches_nothing() {
    // (setting, config, its list, refused name, the client's own list there)
    let rows = [
        (
            "zz_list",
            "zz_list = [\"bad\", \"b\"]",
            json!(["bad", "b"]),
            "zz_list.0",
            json!(["good"]),
        ),
        (
            "zz_list",
            "zz_list = [{ a = 1 }]",
            json!([{"a": 1}]),
            "zz_list.0.a",
            json!([{"b": 2}]),
        ),
        (
            "zz_list",
            "zz_list = [{ a = 1 }]",
            json!([{"a": 1}]),
            "zz_list.0.variant.missing",
            json!([{"b": 2}]),
        ),
        (
            "zz_list",
            "zz_list = [{ l = [1] }]",
            json!([{"l": [1]}]),
            "zz_list.0.l.0",
            json!(["good"]),
        ),
        (
            "zz_map.l",
            "zz_map = { l = [\"bad\"], b = 2 }",
            json!(["bad"]),
            "zz_map.l.0",
            json!(["good"]),
        ),
    ];
    for format in [CHAT, MESSAGES, INVOKE, RESPONSES] {
        for client in CLIENTS {
            if format.egress_is_responses() && client != format.client {
                continue;
            }
            for (setting, config, list, refused, own_list) in rows.clone() {
                for value_alone in [true, false] {
                    for has_own in [false, true] {
                        let name = format!(
                            "{} {client:?} {refused} {config} value {value_alone} own {has_own}",
                            format.name
                        );
                        let bad = list.clone();
                        let seat = Refusing::new(format, move |body| {
                            (at(body, setting)? == &bad).then(|| {
                                if value_alone {
                                    value_refused(format.egress, refused)
                                } else {
                                    field_refused(format.egress, refused)
                                }
                            })
                        });
                        let router = router_of(format, config, &seat);
                        let own = match (has_own, setting) {
                            (false, _) => json!({}),
                            (true, "zz_list") => json!({"zz_list": own_list}),
                            (true, _) => json!({"zz_map": {"l": own_list}}),
                        };

                        let first = turn(&router, request(client, &own), false).await;
                        let second = turn(&router, request(client, &own), true).await;

                        assert!(first.served && second.served, "{name}");
                        let back = (has_own && client == format.client).then_some(own_list.clone());
                        assert_eq!(
                            seat.sent_at(setting),
                            [Some(list.clone()), back.clone(), Some(list.clone()), back],
                            "{name}"
                        );
                        if setting == "zz_map.l" {
                            assert_eq!(seat.sent_at("zz_map.b"), vec![Some(json!(2)); 4], "{name}");
                        }
                        assert!(
                            first.learned().is_empty() && second.learned().is_empty(),
                            "{name}"
                        );
                        assert_eq!(
                            first.lines(),
                            line(setting, "undone_not_remembered", false),
                            "{name}"
                        );
                        assert_eq!(second.lines(), [], "{name}: once");
                    }
                }
            }
        }
    }
}

/// `include` of the config on Responses, refused by an entry: the client's own
/// comes back for a client of any format, else what routectl asks for itself.
#[tokio::test]
async fn a_refused_include_entry_gives_the_clients_include_back() {
    let config = json!(["zz.bad"]);
    let default = json!(["reasoning.encrypted_content"]);
    let clients_own = json!(["message.output_text.logprobs"]);
    for client in CLIENTS {
        for own in [None, Some(&clients_own)] {
            let seat = Refusing::new(RESPONSES, |body| {
                (body["include"][0] == "zz.bad").then(|| {
                    openai_error("Invalid value: 'zz.bad'.", "include[0]", "invalid_value")
                })
            });
            let router = router_of(RESPONSES, "include = [\"zz.bad\"]", &seat);
            let extras = own.map_or(json!({}), |own| json!({"include": own}));

            let first = turn(&router, request(client, &extras), false).await;
            let second = turn(&router, request(client, &extras), true).await;

            let name = format!("{client:?} {own:?}");
            assert!(first.served && second.served, "{name}");
            let back = Some(own.unwrap_or(&default).clone());
            let bad = Some(config.clone());
            assert_eq!(
                seat.sent_at("include"),
                [bad.clone(), back.clone(), bad, back],
                "{name}"
            );
            assert!(first.learned().is_empty(), "{name}");
            assert_eq!(
                first.lines(),
                line("include", "undone_not_remembered", false),
                "{name}"
            );
        }
    }
}

/// The refusal of a client's own entry stays its error after one call, beside no
/// config value or one elsewhere; so does a name that fits an entry of the config's
/// list and another place. A refusal of the list itself is a field's.
#[tokio::test]
async fn only_an_entry_of_the_configs_own_list_is_taken_back() {
    for format in [CHAT, MESSAGES, RESPONSES] {
        for (config, own) in [
            ("", json!({"zz_list": ["bad"]})),
            ("zz_top = 1", json!({"zz_list": ["bad"]})),
            ("zz_map = { l = [\"bad\"] }", json!({"zz_list": ["bad"]})),
            ("zz_list = [\"bad\"]", json!({"zz_list.0": 1})),
        ] {
            for value_alone in [true, false] {
                let name = format!("{} {config} {own} {value_alone}", format.name);
                let seat = Refusing::new(format, move |_| {
                    Some(if value_alone {
                        value_refused(format.egress, "zz_list.0")
                    } else {
                        field_refused(format.egress, "zz_list.0")
                    })
                });
                let router = router_of(format, config, &seat);

                let done = turn(&router, request(format.client, &own), false).await;

                assert!(!done.served, "{name}");
                assert_eq!(seat.calls(), 1, "{name}");
                assert!(
                    done.learned().is_empty() && done.lines().is_empty(),
                    "{name}"
                );
            }
        }
        let seat = refusing_field(format, "zz_list");
        let router = router_of(format, "zz_list = [\"bad\"]", &seat);

        let done = turn(&router, request(format.client, &json!({})), false).await;

        assert_eq!(done.learned(), [key("zz_list")], "{}", format.name);
    }
}

/// A list the client and the config both set is the client's too: taking the
/// config's back changes nothing, so the refusal is the client's error.
#[tokio::test]
async fn a_list_the_client_set_alike_is_not_taken_back() {
    for format in [CHAT, MESSAGES, RESPONSES] {
        for value_alone in [true, false] {
            let name = format!("{} {value_alone}", format.name);
            let seat = Refusing::new(format, move |_| {
                Some(if value_alone {
                    value_refused(format.egress, "zz_list.0")
                } else {
                    field_refused(format.egress, "zz_list.0")
                })
            });
            let router = router_of(format, "zz_list = [\"bad\"]", &seat);
            let own = json!({"zz_list": ["bad"]});

            let done = turn(&router, request(format.client, &own), false).await;

            assert!(!done.served, "{name}");
            assert_eq!(seat.calls(), 1, "{name}");
            assert!(
                done.learned().is_empty() && done.lines().is_empty(),
                "{name}"
            );
        }
    }
}

/// An effort the config set as a list is that list: a refused entry reads as the
/// effort field, and yet no level is replaced or remembered.
#[tokio::test]
async fn a_refused_entry_of_an_effort_list_is_no_effort_level() {
    for format in [MESSAGES, INVOKE] {
        let seat = Refusing::new(format, |body| {
            at(body, "output_config.effort")?.is_array().then(|| {
                anthropic_rejection(
                    "output_config.effort.0: Input should be 'low', 'medium' or 'high'",
                )
            })
        });
        let router = router_of(format, "output_config = { effort = [\"xhigh\"] }", &seat);
        let own = json!({"output_config": {"effort": "xhigh"}});

        let done = turn(&router, request(format.client, &own), false).await;

        assert!(done.served, "{}", format.name);
        assert_eq!(
            seat.sent_at("output_config.effort"),
            [Some(json!(["xhigh"])), Some(json!("xhigh"))],
            "{}",
            format.name
        );
        assert!(done.learned().is_empty(), "{}", format.name);
        assert_eq!(
            done.lines(),
            line("output_config.effort", "undone_not_remembered", false),
            "{}",
            format.name
        );
    }
}

/// A provider may name a member through its object's `type`. The member is taken
/// back at its own place on each request and nothing is remembered, not even where
/// the `type` reads as an index and the name as the member's own.
#[tokio::test]
async fn a_member_named_through_its_objects_type_is_undone_at_its_place() {
    // (config, refused name, setting, its value)
    let rows = [
        (
            "zz_map = { type = \"enabled\", a = 1 }",
            "zz_map.enabled.a",
            "zz_map.a",
            json!(1),
        ),
        (
            "zz_map = { type = \"0\", a = 1 }",
            "zz_map.0.a",
            "zz_map.a",
            json!(1),
        ),
        (
            "zz_map = { type = \"a\", a = { type = \"a\", b = 1 } }",
            "zz_map.a.a.b",
            "zz_map.a.b",
            json!(1),
        ),
        (
            "zz_map = { type = \"0\", \"0\" = [1, 2] }",
            "zz_map.0.0.1",
            "zz_map.0",
            json!([1, 2]),
        ),
        (
            "zz_map = { type = \"enabled\", l = [1] }",
            "zz_map.enabled.l.0",
            "zz_map.l",
            json!([1]),
        ),
        (
            "zz_map = { type = \"enabled\", a = 1 }",
            "zz_map.enabled",
            "zz_map",
            json!({"type": "enabled", "a": 1}),
        ),
        (
            "zz_map = { in = { type = \"enabled\", a = 1 } }",
            "zz_map.in.enabled.a",
            "zz_map.in.a",
            json!(1),
        ),
    ];
    for format in [CHAT, MESSAGES, INVOKE, RESPONSES] {
        for client in CLIENTS {
            if format.egress_is_responses() && client != format.client {
                continue;
            }
            for (config, refused, setting, value) in rows.clone() {
                for value_alone in [true, false] {
                    let name = format!("{} {client:?} {refused} {value_alone}", format.name);
                    let seat = Refusing::new(format, move |body| {
                        at(body, setting).map(|_| {
                            if value_alone {
                                value_refused(format.egress, refused)
                            } else {
                                field_refused(format.egress, refused)
                            }
                        })
                    });
                    let router = router_of(format, config, &seat);

                    let first = turn(&router, request(client, &json!({})), false).await;
                    let second = turn(&router, request(client, &json!({})), true).await;

                    assert!(first.served && second.served, "{name}");
                    assert_eq!(
                        seat.sent_at(setting),
                        [Some(value.clone()), None, Some(value.clone()), None],
                        "{name}"
                    );
                    assert!(
                        first.learned().is_empty() && second.learned().is_empty(),
                        "{name}"
                    );
                    assert_eq!(
                        first.lines(),
                        line(setting, "undone_not_remembered", false),
                        "{name}"
                    );
                }
            }
        }
    }
}

/// A name that fits by keys is that place alone, also where a key on the way is the
/// `type` of its object: a refused field is removed and remembered, a refused value
/// taken back on each request.
#[tokio::test]
async fn a_key_named_like_its_objects_type_is_read_as_the_key() {
    // (config, setting and refused name, its value)
    let of_any_format = [
        (
            "zz_map = { type = \"a\", a = { b = 1 } }",
            "zz_map.a",
            json!({"b": 1}),
        ),
        (
            "zz_map = { type = \"enabled\", a = 1, enabled = { a = 2 } }",
            "zz_map.enabled.a",
            json!(2),
        ),
    ];
    let of_chat = [
        (
            "prediction = { type = \"content\", content = \"zz\" }",
            "prediction.content",
            json!("zz"),
        ),
        (
            "web_search_options = { user_location = { type = \"approximate\", approximate = { country = \"US\" } } }",
            "web_search_options.user_location.approximate",
            json!({"country": "US"}),
        ),
    ];
    for format in [CHAT, MESSAGES, INVOKE, RESPONSES] {
        let is_chat = format.name == CHAT.name;
        let of_format = if is_chat { &of_chat[..] } else { &[] };
        let rows = of_format.iter().chain(&of_any_format).cloned();
        for (config, setting, value) in rows {
            for value_alone in [true, false] {
                let name = format!("{} {config} {value_alone}", format.name);
                let seat = Refusing::new(format, move |body| {
                    at(body, setting).map(|_| {
                        if value_alone {
                            value_refused(format.egress, setting)
                        } else {
                            field_refused(format.egress, setting)
                        }
                    })
                });
                let router = router_of(format, config, &seat);

                let first = turn(&router, request(format.client, &json!({})), false).await;
                let second = turn(&router, request(format.client, &json!({})), true).await;

                assert!(first.served && second.served, "{name}");
                let sent = seat.sent_at(setting);
                if value_alone {
                    let value = Some(value.clone());
                    assert_eq!(sent, [value.clone(), None, value, None], "{name}");
                    assert!(first.learned().is_empty(), "{name}");
                    assert_eq!(
                        first.lines(),
                        line(setting, "undone_not_remembered", false),
                        "{name}"
                    );
                } else {
                    assert_eq!(sent, [Some(value.clone()), None, None], "{name}");
                    assert_eq!(first.learned(), [key(setting)], "{name}");
                    assert_eq!(first.lines(), line(setting, "removed", true), "{name}");
                }
                assert!(second.learned().is_empty(), "{name}");
            }
        }
    }
}

/// Where the `type` names nothing of the config's: a client's own object, an object
/// where the name is a client's by its keys, and the body itself, which is no variant.
/// By its own name the member is still a field, removed and remembered.
#[tokio::test]
async fn a_type_that_names_no_setting_changes_nothing() {
    for format in [CHAT, MESSAGES] {
        for (config, own, refused) in [
            (
                "zz_top = 1",
                json!({"zz_map": {"type": "enabled", "a": 1}}),
                "zz_map.enabled.a",
            ),
            (
                "zz_map = { type = \"enabled\", a = 1 }",
                json!({"zz_map": {"enabled": {"a": 2}}}),
                "zz_map.enabled.a",
            ),
            ("type = \"zz\", zz_a = 1", json!({}), "zz.zz_a"),
        ] {
            let name = format!("{} {config}", format.name);
            let seat = Refusing::new(format, move |_| Some(field_refused(format.egress, refused)));
            let router = router_of(format, config, &seat);

            let done = turn(&router, request(format.client, &own), false).await;

            assert!(!done.served, "{name}");
            assert_eq!(seat.calls(), 1, "{name}");
            assert!(
                done.learned().is_empty() && done.lines().is_empty(),
                "{name}"
            );
        }
        let seat = refusing_field(format, "zz_map.a");
        let router = router_of(format, "zz_map = { type = \"enabled\", a = 1 }", &seat);

        let done = turn(&router, request(format.client, &json!({})), false).await;

        assert_eq!(done.learned(), [key("zz_map.a")], "{}", format.name);
    }
}

/// A place a client's list does not hold is no second place for a config key
/// whose own name reads the same.
#[tokio::test]
async fn a_missing_place_in_a_clients_list_leaves_the_name_to_the_config() {
    let seat = Refusing::new(CHAT, |body| {
        body.get("messages.0.zz_note")
            .map(|_| field_refused(CHAT.egress, "messages.0.zz_note"))
    });
    let router = router_of(CHAT, "\"messages.0.zz_note\" = 1", &seat);

    let done = turn(&router, request(CHAT.client, &json!({})), false).await;

    assert!(done.served);
    assert_eq!(seat.calls(), 2);
    assert!(done.learned().is_empty());
}

/// Messages never takes `thinking` from the config, so the client's is repaired as
/// its own though the config holds the same values.
#[tokio::test]
async fn a_clients_thinking_is_repaired_beside_the_same_config_thinking() {
    let thinking = json!({"type": "enabled", "budget_tokens": 1024});
    for format in [MESSAGES, INVOKE] {
        for config in [
            "",
            "thinking = { type = \"enabled\", budget_tokens = 1024 }",
        ] {
            let seat = Refusing::new(format, |body| {
                (at(body, "thinking.budget_tokens")?.as_u64()? < 2048).then(|| {
                    anthropic_rejection(
                        "thinking.enabled.budget_tokens: Input should be greater than or equal to 2048",
                    )
                })
            });
            let router = router_of(format, config, &seat);
            let mut req = request(format.client, &json!({}));
            req.max_tokens = Some(8192);
            req.reasoning = Some(ReasoningConfig {
                max_tokens: Some(1024),
                enabled: Some(true),
                ..Default::default()
            });
            req.routectl_internal.anthropic_thinking = native_thinking(thinking.clone());

            let done = turn(&router, req, false).await;

            let name = format!("{} {config}", format.name);
            assert!(done.served, "{name}");
            assert_eq!(
                seat.sent_at("thinking.budget_tokens"),
                [Some(json!(1024)), Some(json!(2048))],
                "{name}"
            );
            assert_eq!(done.lines(), [], "{name}");
        }
    }
}

/// A learner that leaves out the index reads an entry of a list as the list. That
/// reading is the setting only when the refusal names the list itself.
#[test]
fn an_entry_of_a_list_never_reads_as_the_list() {
    use crate::router::learn_engine::{RejectionSite, SentEffort, ThinkingShape};
    use crate::router::learn_revert::{MatchedEdit, SentSlot};
    use crate::router::rejection_parser::FieldIdentity;

    let sent = json!({"zz_list": [{"a": 1}]});
    let mut req = request(From::OpenaiIngress, &sent);
    req.routectl_internal.operator_payload_extras = Some(Arc::new(sent.clone()));
    for (named, is_the_list) in [
        (&["zz_list"][..], true),
        (&["zz_list", "0"], false),
        (&["zz_list", "0", "a"], false),
    ] {
        let named: Vec<String> = named.iter().map(ToString::to_string).collect();
        let site = RejectionSite {
            is_second_limit: false,
            search_added_include: false,
            provenance: routectl_core::wire_check::RejectionProvenance::RoutectlAdded,
            in_egress: Some(true),
            matched_edit: MatchedEdit::None,
            locator: None,
            config: crate::router::config_value::refused_setting(&req, &sent, &named),
            sent: SentSlot::default(),
            pending: 0,
            sent_effort: SentEffort::Unknown,
            thinking: ThinkingShape::Unknown,
        };

        let setting: Vec<_> = site.setting().expect("a setting").segments().collect();
        assert_eq!(setting, ["zz_list"], "{named:?}");
        assert_eq!(
            RejectionSite::names_as_setting(Some(&site), &FieldIdentity::folded(["zz_list"])),
            is_the_list,
            "{named:?}"
        );
    }
}

/// Objects whose `type` is also one of their keys let one name be read in very many
/// ways where it does not fit by keys. Reading by keys walks each node once and a
/// config list once more; reading through a `type` walks each node once per number of
/// segments left. Both hold up to the longest name a refusal may give.
#[test]
fn a_name_with_many_readings_is_resolved_in_bounded_steps() {
    use crate::router::config_value::{ConfigRefusal, WALKED, refused_setting};

    const LONGEST: usize = 64;
    // Short names first: work that doubles per level fails there already.
    for bytes in [16, 24, 32, LONGEST] {
        for (case, tail, fits_by_keys) in [
            ("a dotted config key", ".b", true),
            ("a config list by its keys", ".b.0", true),
            ("no config place", ".b", false),
            ("config lists through types", ".b.0", false),
        ] {
            let steps = (bytes - "zz_map".len() - tail.len()) / 2;
            let literal = format!("zz_map{}{tail}", ".a".repeat(steps));
            assert!(routectl_core::is_safe_token(&literal), "{case}: premise");
            let is_list = tail == ".b.0";
            let bottom = if is_list { json!([1]) } else { json!(1) };
            let mut nested = json!({"type": "a", "b": bottom.clone()});
            let depth = if fits_by_keys { steps } else { steps / 2 };
            for _ in 0..depth {
                nested = json!({"type": "a", "a": nested, "b": bottom});
            }
            let mut sent = json!({"zz_map": nested});
            let config = match case {
                "a dotted config key" => {
                    sent[&literal] = json!(1);
                    json!({literal.as_str(): 1})
                }
                "no config place" => json!({"zz_top": 1}),
                _ => sent.clone(),
            };
            let mut req = request(From::OpenaiIngress, &sent);
            req.routectl_internal.operator_payload_extras = Some(Arc::new(config));
            let named: Vec<String> = literal.split('.').map(str::to_owned).collect();

            let refused = refused_setting(&req, &sent, &named);

            let name = format!("{case}, {bytes} bytes");
            let is_expected = match case {
                "a dotted config key" => matches!(refused, Some(ConfigRefusal::Ambiguous)),
                "a config list by its keys" => matches!(refused, Some(ConfigRefusal::Indirect(_))),
                "no config place" => refused.is_none(),
                _ => matches!(refused, Some(ConfigRefusal::Ambiguous)),
            };
            // Per level its object, its `b` and that list's entry; the root and the key.
            let nodes = 3 * (depth + 1) + 2;
            let walks = if fits_by_keys { 1 } else { named.len() + 2 };
            assert!(
                WALKED.get() <= nodes * walks,
                "{name}: {} steps",
                WALKED.get()
            );
            assert!(is_expected, "{name}: {refused:?}");
        }
    }
}

/// Splitting a name at each of its dots walks no more than the body holds.
#[test]
fn a_name_split_at_every_dot_is_resolved_in_bounded_steps() {
    use crate::router::config_value::{ConfigRefusal, WALKED, refused_setting};

    fn node(left: usize, nodes: &mut usize) -> Value {
        *nodes += 1;
        if left == 0 {
            return json!(1);
        }
        let keys = (1..=left).map(|taken| {
            let key = vec!["a"; taken].join(".");
            (key, node(left - taken, nodes))
        });
        Value::Object(keys.collect())
    }
    let mut nodes = 0;
    let sent = node(9, &mut nodes);
    let mut req = request(From::OpenaiIngress, &sent);
    req.routectl_internal.operator_payload_extras = Some(Arc::new(sent.clone()));

    let refused = refused_setting(&req, &sent, &vec!["a".to_owned(); 9]);

    assert!(matches!(refused, Some(ConfigRefusal::Ambiguous)));
    assert_eq!(WALKED.get(), nodes);
}
