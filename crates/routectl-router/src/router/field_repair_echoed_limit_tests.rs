// The output limit a refusal repeats, compared with the one Bedrock Converse
// really sends: beside legacy `enabled` thinking it sends a limit the client
// did not.
// An `include!`d FRAGMENT of `field_repair_chain_tests.rs`, inside its
// `repair_chain` module, sharing its seats, rejections and requests.

#[cfg(feature = "bedrock")]
mod echoed_limit {
    use super::*;

    const CONVERSE: &str = "format = \"bedrock-converse\"\n\
        cloud = { name = \"aws\", region = \"us-east-1\" }\n\
        credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n";
    const ADAPTIVE_PATH: &str = "thinking.type.adaptive";

    /// A client's adaptive thinking with no output limit.
    fn adaptive_req() -> ChatRequest {
        let mut req = wire_checked_adaptive_req();
        req.max_tokens = None;
        let wire = req.routectl_internal.ingress_wire.as_mut().expect("bytes");
        let mut client: serde_json::Value =
            serde_json::from_slice(&wire.bytes).expect("the client body");
        client
            .as_object_mut()
            .expect("an object")
            .remove("max_tokens");
        wire.bytes = serde_json::to_vec(&client).expect("serialize").into();
        req
    }

    fn refuse_adaptive_then(body: &serde_json::Value, repeated: u64) -> Option<Error> {
        let message = if body["additionalModelRequestFields"]["thinking"]["type"] == "adaptive" {
            "adaptive thinking is not supported on this model".to_string()
        } else {
            format!(
                "max_tokens: {repeated} > 1000, which is the maximum allowed number of output \
                 tokens for some-model"
            )
        };
        let body = json!({ "message": message }).to_string();
        Some(Error::upstream("chain-seat", 400, body))
    }

    /// The limit read for the comparison is the one the real Converse body
    /// carries, and the one a repair may change stays unset where Converse
    /// alone filled it.
    ///
    /// Mutation checks: drop the family check in `wire_max_tokens` -> red on
    /// "another vendor's model"; drop the thinking check -> red on "adaptive".
    #[test]
    fn the_limit_compared_is_the_one_the_converse_body_carries() {
        let enabled = json!({"type": "enabled", "budget_tokens": 2048});
        let adaptive = json!({"type": "adaptive"});
        let forced = json!({"type": "tool", "name": "lookup"});
        let claude = CONVERSE_MODEL;
        // (name, model, thinking, forced tool, client limit, configured, sent)
        let rows = [
            ("enabled", claude, &enabled, false, None, 0, Some(64_000)),
            (
                "configured",
                claude,
                &enabled,
                false,
                None,
                8000,
                Some(8000),
            ),
            (
                "client",
                claude,
                &enabled,
                false,
                Some(4096),
                8000,
                Some(4096),
            ),
            ("adaptive", claude, &adaptive, false, None, 8000, None),
            ("a forced tool", claude, &enabled, true, None, 8000, None),
            (
                "a list of one tool",
                claude,
                &enabled,
                true,
                None,
                8000,
                None,
            ),
            (
                "another vendor's model",
                "us.zz.other",
                &enabled,
                false,
                None,
                8000,
                None,
            ),
        ];
        for (name, model, thinking, is_forced, client, configured, sent) in rows {
            let mut req = adaptive_req();
            req.model = model.into();
            req.max_tokens = client;
            req.provider_extras = None;
            req.routectl_internal.anthropic_thinking = native_thinking(thinking.clone());
            req.routectl_internal.max_output_tokens = configured;
            req.routectl_internal.egress =
                Some(routectl_core::wire_check::EgressKind::BedrockConverse);
            if is_forced {
                let tool = json!({"name": "lookup", "input_schema": {"type": "object"}});
                req.tools = Some(vec![serde_json::from_value(tool).expect("a tool")]);
                req.tool_choice = Some(if name == "a list of one tool" {
                    json!({"type": "allowed_tools", "mode": "required", "tools": ["lookup"]})
                } else {
                    forced.clone()
                });
            }

            let body = converse_body_for(model, &req).expect("the body assembles");

            let carried = body["inferenceConfig"]["maxTokens"].as_u64();
            assert_eq!(carried, sent.map(u64::from), "{name}: premise");
            assert_eq!(super::super::super::wire_max_tokens(&req), sent, "{name}");
            assert_eq!(
                super::super::super::emitted_max_tokens(&req),
                client,
                "{name}: what a repair may change"
            );
        }
    }

    /// A refusal of the limit Converse filled in answers the body that was
    /// sent, so it proves the thinking type repaired before it; one repeating
    /// another limit does not.
    #[tokio::test]
    async fn a_refusal_repeating_the_limit_converse_fills_proves_the_repair_before_it() {
        let rows: [(&str, Respond, bool); 2] = [
            (
                "the limit filled",
                |body, _| {
                    let sent = body["inferenceConfig"]["maxTokens"].as_u64();
                    refuse_adaptive_then(body, sent.unwrap_or(0))
                },
                true,
            ),
            (
                "another limit",
                |body, _| refuse_adaptive_then(body, 63_999),
                false,
            ),
        ];
        for (name, respond, proves) in rows {
            let seat = ChainSeat::new(Egress::BedrockConverse, respond);
            let router = chain_router(&[(CONVERSE, &seat)], ONE_ATTEMPT);

            let dispatched = router
                .complete_with_options(adaptive_req(), RouterOptions::new())
                .await;

            assert!(dispatched.result.is_err(), "{name}");
            let bodies = seat.bodies();
            assert_eq!(bodies.len(), 2, "{name}: the limit is not repaired");
            assert_eq!(
                bodies[1]["inferenceConfig"]["maxTokens"], 64_000,
                "{name}: premise"
            );
            assert_eq!(
                succeeded(&dispatched.meta),
                [(ADAPTIVE_PATH, proves, proves)],
                "{name}"
            );
        }
    }
}
