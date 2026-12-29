// A member of an input item the provider refuses, over a real ledger: a Codex
// client sends it on every turn, and it stays out after a restart.
// `include!`d into the `one_call` module of preflight_daemon_one_call_tests.rs,
// whose lanes, clients and readers it uses.

mod input_member {
    use super::*;

    /// The body loses that member and nothing else: a leading developer or system
    /// item keeps its place.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_refused_member_of_an_input_item_stays_out_after_a_restart() {
        let user = |text: &str| json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]});
        let past_reply = json!([
            user("hi"),
            {"type": "message", "role": "assistant", "id": "msg_1", "zz_note": 1,
             "content": [{"type": "output_text", "text": "ok", "annotations": [
                {"type": "url_citation", "start_index": 0, "end_index": 2,
                 "url": "https://example.com/", "title": "t"}]}]},
            user("again")]);
        let leading = |role: &str| {
            json!([
                {"type": "message", "role": role, "id": "msg_0",
                 "content": [{"type": "input_text", "text": "be brief"}]},
                user("hi")])
        };
        for (path, pointer, input) in [
            ("input[1].zz_note", "/input/1/zz_note", past_reply.clone()),
            (
                "input[1].content[0].annotations",
                "/input/1/content/0/annotations",
                past_reply,
            ),
            ("input[0].id", "/input/0/id", leading("developer")),
            ("input[0].id", "/input/0/id", leading("system")),
        ] {
            // Arrange
            let origin = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(move |request: &Request| {
                    let body: Value = serde_json::from_slice(&request.body).expect("a JSON body");
                    if body.pointer(pointer).is_none() {
                        return Lane::Responses.success();
                    }
                    ResponseTemplate::new(400).set_body_json(json!({"error": {
                        "message": format!("Unknown parameter: '{path}'."),
                        "type": "invalid_request_error", "param": path,
                        "code": "unknown_parameter"}}))
                })
                .mount(&origin)
                .await;
            let (config, _ledger) = config_of(Lane::Responses, "");
            let body = json!({"model": MODEL_ALIAS, "input": input});
            let mut kept = input.clone();
            let (place, member) = pointer.rsplit_once('/').expect("a member");
            let place = place.strip_prefix("/input").expect("an input path");
            let node = kept.pointer_mut(place).and_then(Value::as_object_mut);
            assert!(node.expect("a node").remove(member).is_some(), "premise");
            let sent = |bodies: Vec<Value>| -> Vec<(Value, Value)> {
                bodies
                    .into_iter()
                    .map(|mut body| (body["input"].take(), body["instructions"].take()))
                    .collect()
            };
            let as_written = (input, json!(""));
            let without = (kept, json!(""));

            // Act / Assert
            let daemon = boot(&config, Lane::Responses, &origin).await;
            let (status, first) = turn(&daemon, &origin, Client::Responses, &body).await;
            assert_eq!(
                (status, sent(first)),
                (200, vec![as_written, without.clone()]),
                "{path}"
            );
            config_value::await_row(&daemon, &config.usage.db_path).await;
            daemon.shutdown().await;

            let daemon = boot(&config, Lane::Responses, &origin).await;
            let (status, next) = turn(&daemon, &origin, Client::Responses, &body).await;
            assert_eq!(
                (status, sent(next)),
                (200, vec![without]),
                "{path}: restarted"
            );
            daemon.shutdown().await;
        }
    }
}
