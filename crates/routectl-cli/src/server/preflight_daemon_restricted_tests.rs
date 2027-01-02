// The `restricted` flag `/status/models` serves for a refusal learned from a
// real turn, in each wording a provider refuses a parameter in.
// `include!`d into the `one_call` module of preflight_daemon_one_call_tests.rs,
// whose lanes, clients and readers it uses.

mod restricted {
    use super::*;

    const WORDINGS: [(&str, &str, &str); 2] = [
        (
            "Unsupported parameter: '",
            "' is not supported with this model.",
            "unsupported_parameter",
        ),
        ("Unknown parameter: '", "'.", "unknown_parameter"),
    ];

    struct Refused {
        lane: Lane,
        client: Client,
        /// The path the provider names, and where it stands in the body.
        path: &'static str,
        pointer: &'static str,
        /// The path the refusal is learned under.
        learned: &'static str,
        body: Value,
    }

    fn rows() -> Vec<Refused> {
        let with = |client: Client, member: &str, value: Value| {
            let mut body = client.body(None);
            body[member] = value;
            body
        };
        let history = json!([
            {"type": "message", "role": "user",
             "content": [{"type": "input_text", "text": "hi"}]},
            {"type": "message", "role": "assistant", "zz_note": 1,
             "content": [{"type": "output_text", "text": "ok", "zz_mark": 1}]},
            {"type": "message", "role": "user",
             "content": [{"type": "input_text", "text": "again"}]}]);
        let row = |lane, client, path, pointer, learned, body| Refused {
            lane,
            client,
            path,
            pointer,
            learned,
            body,
        };
        let (chat, responses) = (Client::Chat, Client::Responses);
        vec![
            row(
                Lane::Chat,
                chat,
                "zz_top",
                "/zz_top",
                "zz_top",
                with(chat, "zz_top", json!(1)),
            ),
            row(
                Lane::Responses,
                responses,
                "zz_top",
                "/zz_top",
                "zz_top",
                with(responses, "zz_top", json!(1)),
            ),
            row(
                Lane::Responses,
                responses,
                "input[1].zz_note",
                "/input/1/zz_note",
                "input.zz_note",
                with(responses, "input", history.clone()),
            ),
            row(
                Lane::Responses,
                responses,
                "input[1].content[0].zz_mark",
                "/input/1/content/0/zz_mark",
                "input.content.zz_mark",
                with(responses, "input", history),
            ),
            row(
                Lane::Chat,
                chat,
                "reasoning_effort",
                "/reasoning_effort",
                "output_config.effort.none",
                with(chat, "reasoning_effort", json!("none")),
            ),
            row(
                Lane::Responses,
                responses,
                "reasoning.effort",
                "/reasoning/effort",
                "output_config.effort.none",
                with(responses, "reasoning", json!({"effort": "none"})),
            ),
        ]
    }

    /// The served cell of `key` on the lane of `entry`; `None` when no lane has a
    /// column for it.
    async fn cell(daemon: &Daemon, entry: &str, key: &str) -> Option<Value> {
        let panel = get_status(daemon, "/status/models").await;
        let find = |list: &Value, member: &str, value: &str| {
            let list = list.as_array().expect("a list");
            list.iter().find(|row| row[member] == value).cloned()
        };
        let lane = find(
            &available_data(&panel)["rows"],
            "lane",
            &format!("{entry}#{UPSTREAM}"),
        );
        find(&lane.expect("the lane")["capabilities"], "capability", key)
    }

    /// Both wordings show the same cell: restricted with the setting removed. It
    /// is not restricted before the refusal, at the next provider of the chain, or
    /// once the refusal is due for a re-test.
    ///
    /// Mutation check: leave the Responses format out of `is_carried_member_path`
    /// -> red on the members of an input item.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_refusal_learned_in_either_wording_marks_its_model_restricted() {
        for row in rows() {
            for (lead_in, close, code) in WORDINGS {
                // Arrange
                let name = format!("{lead_in}{} on {:?}", row.path, row.lane);
                let (path, pointer, lane) = (row.path, row.pointer, row.lane);
                let origin = MockServer::start().await;
                Mock::given(method("POST"))
                    .respond_with(move |request: &Request| {
                        let body: Value = serde_json::from_slice(&request.body).expect("JSON");
                        if body.pointer(pointer).is_none() {
                            return lane.success();
                        }
                        ResponseTemplate::new(400).set_body_json(json!({"error": {
                            "message": format!("{lead_in}{path}{close}"), "param": path,
                            "type": "invalid_request_error", "code": code}}))
                    })
                    .mount(&origin)
                    .await;
                let (config, _ledger) = chain_config(lane);
                let seats = [
                    (MODEL_NAME, SEAT, lane, &origin),
                    (SECOND_MODEL, SECOND_SEAT, lane, &origin),
                ];
                let daemon = boot_chain(&config, &seats).await;
                let key = format!("{}{}{}", "fie", "ld:", row.learned);
                let before = cell(&daemon, SEAT, &key).await;

                // Act
                let (status, sent) = turn(&daemon, &origin, row.client, &row.body).await;
                config_value::await_row(&daemon, &config.usage.db_path).await;
                let learned = cell(&daemon, SEAT, &key).await.expect("a cell");
                let other = cell(&daemon, SECOND_SEAT, &key).await.expect("a cell");
                let is_lapsed = daemon.live_router().learned_registry().expire_keyed(
                    &lane_key(),
                    &key,
                    lane.kind(),
                    std::time::Instant::now(),
                );
                let due = cell(&daemon, SEAT, &key).await.expect("a cell");
                daemon.shutdown().await;

                // Assert
                assert_eq!((status, sent.len()), (200, 2), "{name}: repaired");
                assert_ne!(
                    before.map(|cell| cell["restricted"].clone()),
                    Some(json!(true)),
                    "{name}: before"
                );
                let shown = |cell: &Value| {
                    ["action", "layer", "refusal_effect", "restricted"]
                        .map(|member| cell[member].clone())
                };
                assert_eq!(
                    shown(&learned),
                    [
                        json!("adjust"),
                        json!("learned"),
                        json!("removed"),
                        json!(true)
                    ],
                    "{name}"
                );
                assert_eq!(other["restricted"], false, "{name}: the next provider");
                assert!(is_lapsed, "{name}: premise");
                assert_eq!(
                    shown(&due),
                    [
                        json!("reprobe"),
                        json!("learned"),
                        json!("due"),
                        json!(false)
                    ],
                    "{name}: due"
                );
            }
        }
    }
}
