// A member of a past reply the provider refuses, over a real ledger: a Codex
// client sends it back on every turn, and it stays out after a restart.
// `include!`d into the `one_call` module of preflight_daemon_one_call_tests.rs,
// whose lanes, clients and readers it uses.

mod input_member {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_refused_member_of_a_past_reply_stays_out_after_a_restart() {
        for (path, pointer) in [
            ("input[1].zz_note", "/input/1/zz_note"),
            (
                "input[1].content[0].annotations",
                "/input/1/content/0/annotations",
            ),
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
            let body = json!({"model": MODEL_ALIAS, "input": [
                {"type": "message", "role": "user",
                 "content": [{"type": "input_text", "text": "hi"}]},
                {"type": "message", "role": "assistant", "id": "msg_1", "zz_note": 1,
                 "content": [{"type": "output_text", "text": "ok", "annotations": [
                    {"type": "url_citation", "start_index": 0, "end_index": 2,
                     "url": "https://example.com/", "title": "t"}]}]},
                {"type": "message", "role": "user",
                 "content": [{"type": "input_text", "text": "again"}]}]});
            let sent = |bodies: Vec<Value>| -> Vec<bool> {
                bodies
                    .iter()
                    .map(|body| body.pointer(pointer).is_some())
                    .collect()
            };

            // Act / Assert
            let daemon = boot(&config, Lane::Responses, &origin).await;
            let (status, first) = turn(&daemon, &origin, Client::Responses, &body).await;
            assert_eq!((status, sent(first)), (200, vec![true, false]), "{path}");
            config_value::await_row(&daemon, &config.usage.db_path).await;
            daemon.shutdown().await;

            let daemon = boot(&config, Lane::Responses, &origin).await;
            let (status, next) = turn(&daemon, &origin, Client::Responses, &body).await;
            assert_eq!(
                (status, sent(next)),
                (200, vec![false]),
                "{path}: restarted"
            );
            daemon.shutdown().await;
        }
    }
}
