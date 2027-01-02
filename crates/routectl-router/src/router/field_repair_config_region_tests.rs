// `inference_geo` from the operator's `payload_extras`, refused as a field.
// An `include!`d FRAGMENT of `field_repair_config_value_tests.rs`, inside its
// `config_value` module, sharing its seat, router and turn helpers.

const GEO: &str = "inference_geo";

/// The refusal in the words of the committed capture.
fn geo_refused() -> Error {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/rejections/anthropic-api/inference-geo-unsupported-organization.json"
    ))
    .expect("fixture parses");
    Error::upstream("chain-seat", 400, fixture["body"].as_str().expect("a body"))
}

fn refusing_geo() -> Arc<Refusing> {
    Refusing::new(MESSAGES, |body| at(body, GEO).map(|_| geo_refused()))
}

/// The value on the wire decides, so a client's other value under it changes
/// nothing.
#[tokio::test]
async fn a_refused_global_of_the_config_is_removed_and_remembered_like_any_setting() {
    for client in [json!({}), json!({ GEO: "global" }), json!({ GEO: "us" })] {
        let seat = refusing_geo();
        let router = router_of(MESSAGES, "inference_geo = \"global\"", &seat);

        let first = turn(&router, request(MESSAGES.client, &client), false).await;
        let second = turn(&router, request(MESSAGES.client, &client), false).await;

        assert!(first.served && second.served, "{client}");
        assert_eq!(
            seat.sent_at(GEO),
            [Some(json!("global")), None, None],
            "{client}"
        );
        assert_eq!(first.learned(), [key(GEO)], "{client}");
        assert_eq!(first.lines(), line(GEO, "removed", true), "{client}");
    }
}

/// Refused as a field in either wording or as a value, already refused there
/// before or not, set on the provider entry or on the model: whatever the client
/// sent, the value goes out and its refusal is the client's error.
#[tokio::test]
async fn any_other_region_of_the_config_is_never_removed() {
    let refusals: [fn() -> Error; 3] = [
        geo_refused,
        || field_refused(MESSAGES.egress, GEO),
        || value_refused(MESSAGES.egress, GEO),
    ];
    let regions = [
        json!("us"),
        json!("eu"),
        json!("GLOBAL"),
        json!(" global"),
        json!(1),
        json!({"region": "global"}),
        json!(["global"]),
    ];
    let clients = [json!({}), json!({ GEO: "global" }), json!({ GEO: "us" })];
    for (words, refusal) in refusals.into_iter().enumerate() {
        for region in &regions {
            for client in &clients {
                for is_learned in [false, true] {
                    for on_model in [false, true] {
                        let name = format!(
                            "words {words} {region} client {client} learned {is_learned} model {on_model}"
                        );
                        let seat =
                            Refusing::new(MESSAGES, move |body| at(body, GEO).map(|_| refusal()));
                        let entry = format!("payload_extras = {}\n", inline_toml(region));
                        let router = if on_model {
                            let extras = Some(json!({ GEO: region }));
                            router_over(MESSAGES.toml, "", "", extras, &[&seat])
                        } else {
                            router_over(MESSAGES.toml, "", &entry, None, &[&seat])
                        };
                        if is_learned {
                            crate::plant_acting_field_verdict_for_tests(
                                &router,
                                MESSAGES.lane,
                                GEO,
                                1,
                            );
                        }

                        let done = turn(&router, request(MESSAGES.client, client), false).await;

                        assert!(!done.served, "{name}");
                        let sent = seat.sent_at(GEO);
                        assert_eq!(sent.len(), 1, "{name}: {sent:?}");
                        assert!(sent[0].is_some(), "{name}");
                        if !region.is_object() {
                            assert_eq!(sent[0].as_ref(), Some(region), "{name}");
                        }
                        assert!(done.learned().is_empty(), "{name}");
                        assert_eq!(done.lines(), [], "{name}");
                    }
                }
            }
        }
    }
}

/// `{ inference_geo = <region> }` as an inline table.
fn inline_toml(region: &Value) -> String {
    let region = match region {
        Value::Object(_) => "{ region = \"global\" }".to_owned(),
        other => other.to_string(),
    };
    format!("{{ {GEO} = {region} }}")
}

/// Every text that refuses a field on `format`, as routectl reads it there.
fn field_refusals(format: Format) -> Vec<(&'static str, Error)> {
    if matches!(format.egress, Egress::Anthropic) {
        let mut refusals = vec![("extra inputs", field_refused(format.egress, GEO))];
        if format.name == MESSAGES.name {
            refusals.push(("captured", geo_refused()));
        }
        return refusals;
    }
    let unsupported = "unsupported_parameter";
    let mut refusals = vec![
        ("unsupported", field_refused(format.egress, GEO)),
        (
            "unknown",
            openai_error(
                &format!("Unknown parameter: '{GEO}'."),
                GEO,
                "unknown_parameter",
            ),
        ),
        (
            "unrecognized",
            openai_error(
                &format!("Unrecognized request argument supplied: {GEO}"),
                GEO,
                "synthetic_code",
            ),
        ),
    ];
    if !format.egress_is_responses() {
        refusals.push(("code", openai_error("synthetic text", GEO, unsupported)));
    }
    refusals
}

/// `global` is the control: each text is one routectl acts on, after the refusal
/// and, once remembered, before sending.
#[tokio::test]
async fn every_readable_field_refusal_leaves_a_chosen_region_and_removes_global() {
    for format in OPEN {
        for wording in 0..field_refusals(format).len() {
            for is_configs in [false, true] {
                for is_learned in [false, true] {
                    for region in ["global", "us"] {
                        let words = field_refusals(format)[wording].0;
                        let name = format!(
                            "{} {words} config {is_configs} learned {is_learned} {region}",
                            format.name
                        );
                        let seat = Refusing::new(format, move |body| {
                            at(body, GEO).map(|_| field_refusals(format).swap_remove(wording).1)
                        });
                        let (extras, client) = if is_configs {
                            (format!("{GEO} = \"{region}\""), json!({}))
                        } else {
                            (String::new(), json!({ GEO: region }))
                        };
                        let router = router_of(format, &extras, &seat);
                        if is_learned {
                            crate::plant_acting_field_verdict_for_tests(
                                &router,
                                format.lane,
                                GEO,
                                1,
                            );
                        }

                        let done = turn(&router, request(format.client, &client), false).await;

                        let sent = match (region, is_learned) {
                            ("us", _) => vec![Some(json!("us"))],
                            (_, false) => vec![Some(json!("global")), None],
                            (_, true) => vec![None],
                        };
                        assert_eq!(seat.sent_at(GEO), sent, "{name}");
                        assert_eq!(done.served, region == "global", "{name}");
                    }
                }
            }
        }
    }
}
