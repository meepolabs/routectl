// Every kind of closed-table repair on a target whose base URL names a server
// on this machine: each refused field is repaired for the request at hand,
// nothing is learned, and what the registry already held is left as it was.
// An `include!`d FRAGMENT of `field_repair_chain_tests.rs`, inside its
// `repair_chain` module, sharing the chain seat and readers.

mod local {
    use super::*;

    const LOCAL: &str = "http://localhost:18080/v1";
    /// A remote host no egress special-cases, so both sides send one body.
    const REMOTE: &str = "https://model.example.test/v1";

    /// `provider_toml` with its `base_url` replaced.
    fn at(base_url: &str, provider_toml: &str) -> String {
        provider_toml
            .lines()
            .map(|line| {
                if line.starts_with("base_url") {
                    format!("base_url = \"{base_url}\"\n")
                } else {
                    format!("{line}\n")
                }
            })
            .collect()
    }

    /// A rewrite and a ceiling in one request, and three drops in another:
    /// the attempts match a remote target's, on every request.
    #[tokio::test]
    async fn every_repair_a_chain_needs_is_made_again_on_each_request() {
        type Case = (
            &'static str,
            Egress,
            &'static str,
            Respond,
            ChatRequest,
            usize,
        );
        let cases: [Case; 2] = [
            (
                "rewrite and ceiling",
                Egress::Anthropic,
                ANTHROPIC_API_TOML,
                two_key,
                two_key_req(),
                2,
            ),
            (
                "three drops",
                Egress::OpenAiCompat,
                OPENAI_COMPAT_TOML,
                |body, _| refuse_first_of(&THREE_KEYS, body),
                compat_req(&THREE_KEYS),
                3,
            ),
        ];
        for (name, egress, provider_toml, respond, req, repairs) in cases {
            let remote = ChainSeat::new(egress, respond);
            let toml = at(REMOTE, provider_toml);
            let router = chain_router(&[(&toml, &remote)], ONE_ATTEMPT);
            let done = router
                .complete_with_options(req.clone(), RouterOptions::new())
                .await;
            assert!(done.result.is_ok(), "{name}: remote control");
            assert_eq!(done.meta.learned_capabilities.len(), repairs, "{name}");
            let expected = remote.bodies();
            assert_eq!(expected.len(), repairs + 1, "{name}: premise");

            let local = ChainSeat::new(egress, respond);
            let toml = at(LOCAL, provider_toml);
            let router = chain_router(&[(&toml, &local)], ONE_ATTEMPT);
            for request in 1..=2 {
                let done = router
                    .complete_with_options(req.clone(), RouterOptions::new())
                    .await;

                assert!(done.result.is_ok(), "{name}: request {request}");
                assert_eq!(
                    local.bodies(),
                    vec![expected.clone(); request].concat(),
                    "{name}: request {request} is repaired as a remote one is",
                );
                assert!(
                    done.meta
                        .field_repairs
                        .iter()
                        .all(|repair| repair.repair_succeeded && !repair.learned),
                    "{name}",
                );
                assert_eq!(done.meta.field_repairs.len(), repairs, "{name}");
                assert!(verdicts(&done.meta).is_empty(), "{name}");
                assert!(router.learned_capability_snapshot().is_empty(), "{name}");
            }
        }
    }

    /// Hold a negative on `temperature` for the first seat that has lapsed, as
    /// an entry that was remote when it learned one would.
    fn plant_lapsed(router: &Router, lane: &str, provider_kind: &str) {
        use crate::learned_capability::{EntryVerdict, ExportedEntry};
        let stamped = std::time::Instant::now();
        router
            .learned_registry()
            .import_entries(vec![ExportedEntry {
                state_key: lane.into(),
                feature_key: key("temperature"),
                provider_kind: provider_kind.into(),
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
    }

    /// A repaired success says nothing about the field that was left out, so
    /// a lapsed verdict on it is not cleared.
    ///
    /// Mutation check: drop the `release_fields` call in
    /// `AttemptLearning::on_success` -> red (a `cleared` event rides out).
    #[tokio::test]
    async fn a_repaired_request_does_not_clear_a_lapsed_verdict_on_the_field_it_left_out() {
        let seat = ChainSeat::new(Egress::OpenAiCompat, |body, _| {
            refuse_first_of(&["temperature"], body)
        });
        let toml = at(LOCAL, OPENAI_COMPAT_TOML);
        let router = chain_router(&[(&toml, &seat)], ONE_ATTEMPT);
        plant_lapsed(&router, "p0#acme-chat-1", "openai-compat");

        for request in 1..=2 {
            let done = router
                .complete_with_options(compat_req(&["temperature"]), RouterOptions::new())
                .await;

            assert!(done.result.is_ok(), "request {request}");
            assert_eq!(seat.calls(), 2 * request, "request {request}: repaired");
            assert!(
                done.meta.cleared_capabilities.is_empty(),
                "request {request}: no event row: {:?}",
                done.meta.cleared_capabilities,
            );
            assert!(verdicts(&done.meta).is_empty(), "request {request}");
            let resident = router.learned_capability_snapshot();
            assert_eq!(resident.len(), 1, "request {request}: kept as it was");
        }
    }

    /// The outcome of every re-probe the walk still held when it settled.
    fn settled_reprobes(events: &[routectl_testkit::CapturedEvent]) -> Vec<String> {
        events
            .iter()
            .filter(|event| event.field("event") == Some("probe_settlement"))
            .map(|event| event.field("outcome").expect("an outcome").to_string())
            .collect()
    }

    /// Letting go of held field re-probes changes no remote walk: one that can
    /// settle still settles its re-probe as before and learns, and one that
    /// cannot (learning off, a token count that discards its rows) repairs
    /// holding none. The local walk is the one that holds a re-probe and lets
    /// it go.
    ///
    /// Mutation checks: answer `self.applied` alone in
    /// `repaired_without_settling` -> red on the settling row; return the
    /// admissions from the count adapter's `settle_probe_admissions` -> red on
    /// the token-count row.
    #[tokio::test]
    async fn no_remote_walk_that_cannot_settle_holds_a_field_reprobe() {
        type Case = (
            &'static str,
            &'static str,
            bool,
            bool,
            &'static [&'static str],
            usize,
        );
        let cases: [Case; 4] = [
            ("local", LOCAL, true, false, &["other_error"], 0),
            ("remote, settling", REMOTE, true, false, &["success"], 1),
            ("remote, learning off", REMOTE, false, false, &[], 0),
            ("remote, result-only count", REMOTE, true, true, &[], 0),
        ];
        for (name, base_url, learning, count, held, learned) in cases {
            let seat = ChainSeat::new(Egress::Anthropic, |body, _| {
                body.get("temperature")
                    .is_some()
                    .then(|| anthropic_rejection("temperature: Extra inputs are not permitted"))
            });
            let toml = at(base_url, ANTHROPIC_API_TOML);
            let extra = format!("[capability]\nenabled = {learning}\n{ONE_ATTEMPT}");
            let router = chain_router(&[(&toml, &seat)], &extra);
            plant_lapsed(&router, "p0#upstream", "anthropic-api");
            let mut req = anthropic_req(1024, false);
            req.temperature = Some(0.5);
            req.routectl_internal.anthropic_thinking = routectl_core::AnthropicThinking::SentNone;

            let (rows, events) = routectl_testkit::with_capture(Box::pin(async {
                if count {
                    router.count_tokens(req).await.expect("the count serves");
                    return 0;
                }
                let done = router
                    .complete_with_options(req, RouterOptions::new())
                    .await;
                assert!(done.result.is_ok(), "{name}: {:?}", done.result.err());
                done.meta.learned_capabilities.len()
            }))
            .await;

            assert_eq!(seat.calls(), 2, "{name}: premise: repaired once");
            assert_eq!(settled_reprobes(&events), held, "{name}");
            assert_eq!(rows, learned, "{name}");
        }
    }
}
