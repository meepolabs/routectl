// The refusal `Unknown parameter: '<path>'.` on the Chat and Responses formats:
// what is left out, sent again, remembered and shown, for a member the client
// sent, a field routectl wrote and a setting of the config.
// An `include!`d FRAGMENT of `field_repair_config_value_tests.rs`, inside its
// `config_value` module, sharing the formats, seats and readers.

/// The refusal of `path` in OpenAI's own words for a member it does not know.
fn unknown_parameter(path: &str) -> Error {
    openai_error(
        &format!("Unknown parameter: '{path}'."),
        path,
        "unknown_parameter",
    )
}

/// Refuse the field at `path` as unknown whenever the body holds it.
fn not_knowing(format: Format, path: &'static str) -> Arc<Refusing> {
    Refusing::new(format, move |body| {
        at(body, path).map(|_| unknown_parameter(path))
    })
}

/// `req` with `edit` made to the bytes the client sent.
fn as_sent(mut req: ChatRequest, edit: impl FnOnce(&mut Value)) -> ChatRequest {
    let wire = req.routectl_internal.ingress_wire.as_mut().expect("a wire");
    let mut client: Value = serde_json::from_slice(&wire.bytes).expect("JSON");
    edit(&mut client);
    wire.bytes = serde_json::to_vec(&client).expect("serialize").into();
    req
}

/// The client's own member, and its `temperature` on Chat, are refused once,
/// left out of the retry, learned, and left out of the next request, whole and
/// streamed. Nothing else of the body changes.
#[tokio::test]
async fn a_member_the_provider_does_not_know_is_left_out_and_learned() {
    let own = |from| request(from, &json!({"zz_top": 1, "zz_own": 2}));
    let warm = |from| {
        let mut req = request(from, &json!({"zz_own": 2}));
        req.temperature = Some(0.5);
        as_sent(req, |client| client["temperature"] = json!(0.5))
    };
    type Make = fn(From) -> ChatRequest;
    let rows: [(Format, &'static str, Make); 4] = [
        (RESPONSES, "zz_top", own),
        (CHAT, "zz_top", own),
        (CHAT_MANTLE, "zz_top", own),
        (CHAT, "temperature", warm),
    ];
    for (format, path, make) in rows {
        for stream in [false, true] {
            let name = format!("{} {path} stream {stream}", format.name);
            let seat = not_knowing(format, path);
            let router = router_of(format, "", &seat);

            let first = turn(&router, make(format.client), stream).await;
            let second = turn(&router, make(format.client), stream).await;

            assert!(first.served && second.served, "{name}");
            let bodies = seat.inner.bodies();
            let mut kept = bodies[0].clone();
            let sent = kept.as_object_mut().expect("an object").remove(path);
            assert!(sent.is_some(), "{name}: premise");
            assert_eq!(bodies[1..], [kept.clone(), kept], "{name}");
            assert_eq!(first.learned(), [key(path)], "{name}");
            assert!(second.meta.field_repairs.is_empty(), "{name}");
        }
    }
}

/// `from`'s turn with a function, a `search` tool and, from a Responses client, a
/// `local_shell` tool, the function and the shell each carrying a member of their
/// own, beside `zz_top`.
fn searching(from: From, search: &Value) -> ChatRequest {
    let shell = json!({"type": "local_shell", "zz_shell": 1});
    let mut req = tool_request(from, None);
    req.tool_choice = None;
    req.provider_extras = Some(json!({"zz_top": 1}));
    let tools = req.tools.as_mut().expect("tools");
    let routectl_core::ToolDef::Custom(function) = &mut tools[0] else {
        panic!("a function");
    };
    function.extras.insert("zz_note".into(), json!(1));
    tools.push(routectl_core::ToolDef::Other(search.clone()));
    if from == From::ResponsesIngress {
        tools.push(routectl_core::ToolDef::Other(shell.clone()));
    }
    let function = json!({"type": "function", "name": "lookup",
        "parameters": {"type": "object"}, "zz_note": 1});
    as_sent(req, |client| {
        client["zz_top"] = json!(1);
        client["tools"] = json!([function, search, shell]);
    })
}

/// Beside a web search, in both wordings: a refused member a carrier holds goes
/// alone and the search stays; one of the search tool itself, or the limit
/// routectl writes for it, takes the search along; any other costs at most one
/// call more and is returned. No refusal says anything about the search.
///
/// Mutation checks: drop `carries_refused_member` from `refused_client_member`
/// -> red on the search's member; drop the `SEARCH_LIMIT` arm of
/// `may_name_the_search` -> red on the search's limit.
#[tokio::test]
async fn a_refused_member_costs_the_search_only_where_it_is_the_searchs() {
    const KEPT: &[bool] = &[true, true];
    const LEFT_OUT: &[bool] = &[true, false];
    let own = json!({"type": "web_search", "zz_knob": 1});
    let claude = json!({"type": "web_search_20250305", "name": "web_search", "max_uses": 3});
    let (codex, messages) = (From::ResponsesIngress, From::AnthropicIngress);
    // (client, its search, the refused path, what only that member spells,
    // answered, whether each call offered the search)
    let rows = [
        (codex, &own, "zz_top", "zz_top", true, KEPT),
        (codex, &own, "tools[0].zz_note", "zz_note", true, KEPT),
        (codex, &own, "tools[1].zz_knob", "zz_knob", true, LEFT_OUT),
        (
            messages,
            &own,
            "tools[1].zz_knob",
            "zz_knob",
            true,
            LEFT_OUT,
        ),
        (
            messages,
            &claude,
            "max_tool_calls",
            "max_tool_calls",
            true,
            LEFT_OUT,
        ),
        (codex, &own, "tools[0].name", "\"lookup\"", false, LEFT_OUT),
        (
            codex,
            &own,
            "tools[2].zz_shell",
            "zz_shell",
            false,
            LEFT_OUT,
        ),
        (codex, &own, "store", "\"store\"", false, &[true]),
        (
            codex,
            &own,
            "instructions",
            "\"instructions\"",
            false,
            &[true],
        ),
    ];
    for (client, search, path, spelled, answered, searches) in rows {
        for is_unknown in [false, true] {
            let name = format!("{client:?} {path} unknown {is_unknown}");
            let seat = Refusing::new(RESPONSES, move |body| {
                body.to_string().contains(spelled).then(|| {
                    if is_unknown {
                        unknown_parameter(path)
                    } else {
                        field_refused(RESPONSES.egress, path)
                    }
                })
            });
            let router = router_of(RESPONSES, "", &seat);

            let done = turn(&router, searching(client, search), false).await;

            assert_eq!(done.served, answered, "{name}");
            let offered: Vec<bool> = seat
                .inner
                .bodies()
                .iter()
                .map(|body| body["tools"].to_string().contains("\"web_search\""))
                .collect();
            assert_eq!(offered, searches, "{name}");
            let learned = done.learned();
            assert_eq!(learned.len(), usize::from(searches == KEPT), "{name}");
            let is_about_a_field = crate::field_capability::capability_key_is_field_verdict;
            assert!(learned.iter().all(|key| is_about_a_field(key)), "{name}");
        }
    }
}

/// A field routectl wrote, and a `tool_choice.function`, stay in the body: the
/// client gets the refusal after one call, and nothing is learned.
#[tokio::test]
async fn a_field_that_is_no_member_of_the_client_stays_and_its_refusal_is_returned() {
    let plain = |from| request(from, &json!({}));
    let picked = |from| {
        let choice = json!({"type": "function", "function": {"name": "lookup"}});
        let mut req = tool_request(from, None);
        req.tool_choice = Some(choice.clone());
        as_sent(req, |client| client["tool_choice"] = choice)
    };
    type Make = fn(From) -> ChatRequest;
    let rows: [(Format, From, &'static str, Make); 7] = [
        (RESPONSES, From::ResponsesIngress, "store", plain),
        (RESPONSES, From::AnthropicIngress, "store", plain),
        (RESPONSES, From::ResponsesIngress, PARALLEL, plain),
        (RESPONSES, From::ResponsesIngress, "instructions", plain),
        (CHAT, From::ResponsesIngress, "max_tokens", plain),
        (CHAT, From::OpenaiIngress, "tool_choice.function", picked),
        (CHAT, From::ResponsesIngress, "tool_choice.function", picked),
    ];
    for (format, client, path, make) in rows {
        let name = format!("{} {client:?} {path}", format.name);
        let seat = not_knowing(format, path);
        let router = router_of(format, "", &seat);

        let done = turn(&router, make(client), false).await;

        assert!(!done.served, "{name}");
        assert_eq!(seat.calls(), 1, "{name}");
        assert!(done.learned().is_empty(), "{name}");
        assert!(done.meta.field_repairs.is_empty(), "{name}");
    }

    let seat = Refusing::new(RESPONSES, |_| {
        Some(unknown_parameter("tool_choice.function"))
    });
    let router = router_of(RESPONSES, "", &seat);
    let done = turn(&router, picked(RESPONSES.client), false).await;
    assert!(!done.served, "a flat choice holds no such member");
    assert_eq!(seat.sent_at("tool_choice.function"), [None]);
    assert!(done.learned().is_empty());
}

/// The one-call choice of a Messages client goes out as `parallel_tool_calls` on
/// Chat. Refused, it is left out and learned, and each request that loses it is
/// recorded as having lost it, the later ones too.
#[tokio::test]
async fn a_one_call_choice_the_provider_does_not_know_is_recorded_lost_each_time() {
    use crate::router::field_preflight::FIELD_PREFLIGHT_ACTION_LOSSY_DROP;
    let seat = not_knowing(CHAT, PARALLEL);
    let router = router_of(CHAT, "", &seat);
    let ask = || tool_request(From::AnthropicIngress, Some(false));

    let first = turn(&router, ask(), false).await;
    assert!(first.served);
    assert_eq!(first.learned(), [key(PARALLEL)]);
    assert_eq!(
        first.meta.field_repairs[0].action,
        "field_lossy_drop_repair"
    );

    for later in 1..=2 {
        let next = turn(&router, ask(), false).await;
        assert!(next.served, "{later}");
        let lost =
            next.meta.field_preflight.iter().filter(|record| {
                record.acted && record.reason == FIELD_PREFLIGHT_ACTION_LOSSY_DROP
            });
        assert_eq!(lost.count(), 1, "{later}");
    }
    assert_eq!(
        seat.sent_at(PARALLEL),
        [Some(json!(false)), None, None, None]
    );
}

/// A setting of the config is left out, learned and shown as removed, for a
/// client of the format and of another one.
#[tokio::test]
async fn a_setting_the_provider_does_not_know_is_removed_and_shown_as_removed() {
    for (format, client) in [
        (RESPONSES, From::ResponsesIngress),
        (CHAT, From::OpenaiIngress),
        (CHAT, From::AnthropicIngress),
    ] {
        let name = format!("{} {client:?}", format.name);
        let seat = not_knowing(format, "zz_top");
        let router = router_of(format, "zz_top = 1", &seat);

        let first = turn(&router, request(client, &json!({})), false).await;
        let second = turn(&router, request(client, &json!({})), false).await;

        assert!(first.served && second.served, "{name}");
        assert_eq!(
            seat.sent_at("zz_top"),
            [Some(json!(1)), None, None],
            "{name}"
        );
        assert_eq!(first.learned(), [key("zz_top")], "{name}");
        assert_eq!(first.lines(), line("zz_top", "removed", true), "{name}");
        let (_, effect) = router.shown_refusal_for_tests(format.lane, &key("zz_top"));
        assert_eq!(effect, Some("removed"), "{name}");
    }
}

/// Responses always sends `parallel_tool_calls`: the setting goes, routectl's
/// own value is refused next, and the client gets that refusal.
#[tokio::test]
async fn a_refused_parallel_setting_on_responses_ends_after_one_retry() {
    let seat = not_knowing(RESPONSES, PARALLEL);
    let router = router_of(RESPONSES, "parallel_tool_calls = false", &seat);

    let done = turn(&router, request(RESPONSES.client, &json!({})), false).await;

    assert!(!done.served);
    assert_eq!(
        seat.sent_at(PARALLEL),
        [Some(json!(false)), Some(json!(true))]
    );
    assert!(done.learned().is_empty());
    assert_eq!(done.lines(), line(PARALLEL, "removed", false));
}

/// Where the message and `error.param` name different members, nothing is left
/// out on either format.
#[tokio::test]
async fn a_refusal_naming_two_members_removes_neither() {
    for format in [CHAT, RESPONSES] {
        let seat = Refusing::new(format, |body| {
            at(body, "zz_top").map(|_| {
                openai_error(
                    "Unknown parameter: 'zz_top'.",
                    "zz_own",
                    "unknown_parameter",
                )
            })
        });
        let router = router_of(format, "", &seat);
        let own = json!({"zz_top": 1, "zz_own": 2});

        let done = turn(&router, request(format.client, &own), false).await;

        assert!(!done.served, "{}", format.name);
        assert_eq!(seat.calls(), 1, "{}", format.name);
        assert!(done.learned().is_empty(), "{}", format.name);
    }
}

/// A refusal that names no search, released to the retry without it, leaves a
/// remembered refusal of the search that is due for a re-test as it was: neither
/// confirmed nor cleared.
#[tokio::test]
async fn a_refusal_of_another_tool_says_nothing_about_a_remembered_search() {
    use crate::learned_capability::{EntryVerdict, ExportedEntry};
    let own = json!({"type": "web_search", "zz_knob": 1});
    for (path, spelled) in [
        ("tools[0].name", "\"lookup\""),
        ("tools[2].zz_shell", "zz_shell"),
        ("tools[1].zz_knob", "zz_knob"),
    ] {
        for is_unknown in [false, true] {
            let name = format!("{path} unknown {is_unknown}");
            let seat = Refusing::new(RESPONSES, move |body| {
                body.to_string().contains(spelled).then(|| {
                    if is_unknown {
                        unknown_parameter(path)
                    } else {
                        field_refused(RESPONSES.egress, path)
                    }
                })
            });
            let router = router_of(RESPONSES, "", &seat);
            let stamped = std::time::Instant::now();
            router
                .learned_registry()
                .import_entries(vec![ExportedEntry {
                    state_key: RESPONSES.lane.into(),
                    feature_key: "web_search".into(),
                    provider_kind: "openai-responses".into(),
                    verdict: EntryVerdict::Negative,
                    signal: routectl_core::capability::SignalTier::SelfIdentifying,
                    observations: 1,
                    first_seen: stamped,
                    last_seen: stamped,
                    expires_at: stamped,
                    phase: routectl_core::capability::FailurePhase::F1,
                    source: routectl_core::capability::EvidenceSource::Live,
                    in_flight: false,
                    consecutive_failed_probes: 0,
                    evidence_class: None,
                }]);
            let before = router.learned_registry().export_entries();
            assert_eq!(before.len(), 1, "{name}: premise");

            let done = turn(&router, searching(From::ResponsesIngress, &own), false).await;

            assert_eq!(seat.calls(), 2, "{name}: premise: asked again");
            assert!(done.learned().is_empty(), "{name}");
            assert!(done.meta.cleared_capabilities.is_empty(), "{name}");
            let after = router.learned_registry().export_entries();
            assert_eq!(format!("{after:?}"), format!("{before:?}"), "{name}");
        }
    }
}

/// Both wordings of a refusal of `path`, in [`RESPONSES`]'s envelope.
fn either_refusal(is_unknown: bool, path: &str) -> Error {
    if is_unknown {
        unknown_parameter(path)
    } else {
        field_refused(RESPONSES.egress, path)
    }
}

/// A refused `max_tool_calls` belongs to whoever set it: routectl's own, written
/// for a Messages client's search limit, goes with the search; the client's and
/// the config's go alone, are learned, and leave the search in.
///
/// Mutation check: name another member in `SEARCH_LIMIT` -> red on routectl's.
#[tokio::test]
async fn a_refused_limit_on_tool_calls_goes_with_whoever_set_it() {
    const LIMIT: &str = "max_tool_calls";
    let own = json!({"type": "web_search"});
    let claude = json!({"type": "web_search_20250305", "name": "web_search", "max_uses": 3});
    let limited = || {
        let mut req = searching(From::ResponsesIngress, &own);
        req.provider_extras = Some(json!({"zz_top": 1, LIMIT: 3}));
        as_sent(req, |client| client[LIMIT] = json!(3))
    };
    for is_unknown in [false, true] {
        for (name, config, req, keeps_search) in [
            (
                "routectl",
                "",
                searching(From::AnthropicIngress, &claude),
                false,
            ),
            ("client", "", limited(), true),
            (
                "config",
                "max_tool_calls = 3",
                searching(From::ResponsesIngress, &own),
                true,
            ),
        ] {
            let name = format!("{name} unknown {is_unknown}");
            let seat = Refusing::new(RESPONSES, move |body| {
                at(body, LIMIT).map(|_| either_refusal(is_unknown, LIMIT))
            });
            let router = router_of(RESPONSES, config, &seat);

            let done = turn(&router, req, false).await;

            assert!(done.served, "{name}");
            assert_eq!(seat.sent_at(LIMIT), [Some(json!(3)), None], "{name}");
            let bodies = seat.inner.bodies();
            let is_offered = bodies[1]["tools"].to_string().contains("web_search");
            assert_eq!(is_offered, keeps_search, "{name}");
            let learned = if keeps_search {
                vec![key(LIMIT)]
            } else {
                vec![]
            };
            assert_eq!(done.learned(), learned, "{name}");
        }
    }
}

/// A refusal is taken at its word: a provider that objects to the search and
/// names `store` gets no second call, and the client gets its refusal.
#[tokio::test]
async fn a_refusal_that_names_the_wrong_field_is_taken_at_its_word() {
    let own = json!({"type": "web_search"});
    for is_unknown in [false, true] {
        let seat = Refusing::new(RESPONSES, move |body| {
            let offers = body["tools"].to_string().contains("web_search");
            offers.then(|| either_refusal(is_unknown, "store"))
        });
        let router = router_of(RESPONSES, "", &seat);

        let done = turn(&router, searching(From::ResponsesIngress, &own), false).await;

        assert!(!done.served, "unknown {is_unknown}");
        assert_eq!(seat.calls(), 1, "unknown {is_unknown}");
    }
}

/// A provider that refuses every attempt in the same words is called twice at
/// most, whole and streamed. Only a member of another tool costs a third call:
/// once it is gone, a refusal among the tools may be about the search.
#[tokio::test]
async fn a_provider_that_repeats_its_refusal_is_not_asked_without_end() {
    let own = json!({"type": "web_search", "zz_knob": 1});
    let choice = json!({"type": "function", "name": "lookup"});
    for (path, calls) in [
        ("zz_top", 2),
        ("tools[0].zz_note", 3),
        ("tools[0].name", 2),
        ("tools[1].zz_knob", 2),
        ("tools[2].zz_shell", 2),
        ("tools[2].type", 2),
        ("tool_choice.name", 2),
        ("include", 2),
        ("max_tool_calls", 2),
        ("store", 1),
    ] {
        for (is_unknown, stream) in [(false, false), (false, true), (true, false), (true, true)] {
            let name = format!("{path} unknown {is_unknown} stream {stream}");
            let seat = Refusing::new(RESPONSES, move |_| Some(either_refusal(is_unknown, path)));
            let router = router_of(RESPONSES, "", &seat);
            let mut req = searching(From::ResponsesIngress, &own);
            let mut extras = json!({"zz_top": 1});
            if path == "include" {
                extras["include"] = json!(["web_search_call.action.sources"]);
            }
            if path == "max_tool_calls" {
                extras["max_tool_calls"] = json!(3);
            }
            req.provider_extras = Some(extras.clone());
            let picks = path == "tool_choice.name";
            if picks {
                req.tool_choice = Some(choice.clone());
            }
            let req = as_sent(req, |client| {
                for (key, value) in extras.as_object().expect("an object") {
                    client[key] = value.clone();
                }
                if picks {
                    client["tool_choice"] = choice.clone();
                }
            });

            let done = turn(&router, req, stream).await;

            assert!(!done.served, "{name}");
            assert_eq!(seat.calls(), calls, "{name}");
        }
    }
}

/// A provider that names another member of the client's on every attempt is
/// asked once for each repair a request is allowed, and once before them.
#[tokio::test]
async fn a_provider_that_names_another_member_each_time_ends_with_the_repairs() {
    use crate::router::repair_budget::REPAIRS_PER_REQUEST;
    let members: serde_json::Map<String, Value> = (0..=REPAIRS_PER_REQUEST + 1)
        .map(|at| (format!("zz_{at}"), json!(1)))
        .collect();
    let members = Value::Object(members);
    for (is_unknown, stream) in [(false, false), (false, true), (true, false), (true, true)] {
        let name = format!("unknown {is_unknown} stream {stream}");
        let seat = Refusing::new(RESPONSES, move |body| {
            let mut names = body.as_object().expect("an object").keys();
            names
                .find(|name| name.starts_with("zz_"))
                .map(|name| either_refusal(is_unknown, name))
        });
        let router = router_of(RESPONSES, "", &seat);

        let done = turn(&router, request(RESPONSES.client, &members), stream).await;

        assert!(!done.served, "{name}");
        assert_eq!(seat.calls(), usize::from(REPAIRS_PER_REQUEST) + 1, "{name}");
    }
}

/// The client's own member goes and is learned alike in each of the three
/// wordings that refuse one; where the message and `error.param` name different
/// members, neither goes.
///
/// Mutation check: drop any one template from `unsupported_parameter` -> red.
#[tokio::test]
async fn a_refused_member_is_answered_alike_in_every_wording() {
    let own = json!({"zz_top": 1, "zz_own": 2});
    let wordings: [(&'static str, &'static str); 3] = [
        (
            "Unsupported parameter: 'zz_top' is not supported with this model.",
            "unsupported_parameter",
        ),
        ("Unknown parameter: 'zz_top'.", "unknown_parameter"),
        (
            "Unrecognized request argument supplied: zz_top",
            "invalid_request_error",
        ),
    ];
    for format in [CHAT, RESPONSES] {
        for (message, code) in wordings {
            for (param, agrees) in [("zz_top", true), ("zz_own", false)] {
                // The code alone refuses what `error.param` names on Chat.
                let code = if agrees {
                    code
                } else {
                    "invalid_request_error"
                };
                let name = format!("{} {message} param {param}", format.name);
                let seat = Refusing::new(format, move |body| {
                    at(body, "zz_top").map(|_| openai_error(message, param, code))
                });
                let router = router_of(format, "", &seat);

                let first = turn(&router, request(format.client, &own), false).await;
                let second = turn(&router, request(format.client, &own), false).await;

                assert_eq!([first.served, second.served], [agrees; 2], "{name}");
                let sent = Some(json!(1));
                let expected = if agrees {
                    vec![sent, None, None]
                } else {
                    vec![sent.clone(), sent]
                };
                assert_eq!(seat.sent_at("zz_top"), expected, "{name}");
                assert!(seat.sent_at("zz_own").iter().all(Option::is_some), "{name}");
                let learned = if agrees { vec![key("zz_top")] } else { vec![] };
                assert_eq!(first.learned(), learned, "{name}");
            }
        }
    }
}
