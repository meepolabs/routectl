// `client_metadata` per auth surface: Bedrock Mantle ships only the
// operator's own `payload_extras` value and withholds, declares and counts
// the client's; every other surface forwards the merged value.
//
// `include!`d into `request_tests.rs`; all top-level imports live there.

const PLANTED_INSTALLATION_ID: &str = "iid-planted-7q3";

fn client_metadata_with_identity() -> Value {
    json!({"x-codex-installation-id": PLANTED_INSTALLATION_ID, "team": "a"})
}

/// A request whose merged extras carry `merged` as `client_metadata`, with
/// `operator` recorded as the operator's own `payload_extras` value.
fn req_with_client_metadata(merged: Value, operator: Option<Value>) -> ChatRequest {
    let mut req = req_with(vec![user_text("hi")]);
    req.provider_extras = Some(json!({ "client_metadata": merged }));
    req.routectl_internal.operator_payload_extras =
        operator.map(|value| std::sync::Arc::new(json!({ "client_metadata": value })));
    req
}

fn fingerprint_strips(
    edits: &[DeclaredRequestEdit],
) -> Vec<(String, routectl_core::wire_check::EditKind)> {
    edits
        .iter()
        .filter(|(site, _, _)| *site == routectl_core::wire_check::EditSite::ClientFingerprintStrip)
        .map(|(_, path, kind)| (path.clone(), *kind))
        .collect()
}

struct ClientMetadataRow {
    name: &'static str,
    merged: Value,
    operator: Option<Value>,
    shipped: Option<Value>,
    counted: u64,
    declared: &'static [&'static str],
}

fn mantle_client_metadata_rows() -> Vec<ClientMetadataRow> {
    vec![
        ClientMetadataRow {
            name: "client only",
            merged: client_metadata_with_identity(),
            operator: None,
            shipped: None,
            counted: 1,
            declared: &["/client_metadata"],
        },
        ClientMetadataRow {
            name: "client non-object value",
            merged: json!(PLANTED_INSTALLATION_ID),
            operator: None,
            shipped: None,
            counted: 1,
            declared: &["/client_metadata"],
        },
        ClientMetadataRow {
            name: "operator only",
            merged: json!({"cost_center": "ops"}),
            operator: Some(json!({"cost_center": "ops"})),
            shipped: Some(json!({"cost_center": "ops"})),
            counted: 0,
            declared: &[],
        },
        ClientMetadataRow {
            name: "operator and client",
            merged: json!({
                "cost_center": "ops",
                "x-codex-installation-id": PLANTED_INSTALLATION_ID,
            }),
            operator: Some(json!({"cost_center": "ops"})),
            shipped: Some(json!({"cost_center": "ops"})),
            counted: 1,
            declared: &["/client_metadata/*"],
        },
    ]
}

#[test]
fn mantle_withholds_the_client_metadata_and_ships_only_the_operator_value() {
    use routectl_core::wire_check::EditKind;
    for row in mantle_client_metadata_rows() {
        // Arrange
        let req = req_with_client_metadata(row.merged.clone(), row.operator.clone());
        let before = responses_fingerprint_strip_count();

        // Act
        let (wire, edits) = translate_declaring(&cfg_bedrock_mantle(), &req);

        // Assert
        let name = row.name;
        assert_eq!(
            wire.get("client_metadata"),
            row.shipped.as_ref(),
            "{name}: {wire}"
        );
        assert!(
            !wire.to_string().contains(PLANTED_INSTALLATION_ID),
            "{name}: {wire}"
        );
        assert_eq!(
            responses_fingerprint_strip_count() - before,
            row.counted,
            "{name}: policy actions"
        );
        let want: Vec<(String, EditKind)> = row
            .declared
            .iter()
            .map(|path| ((*path).to_string(), EditKind::Remove))
            .collect();
        assert_eq!(fingerprint_strips(&edits), want, "{name}: {edits:?}");
    }
}

/// The same input on the ChatGPT-OAuth (codex) and api-key surfaces reaches
/// the wire as merged, with no withhold counted or declared.
#[test]
fn client_metadata_forwards_as_merged_off_mantle() {
    for (surface, cfg) in [("chatgpt-oauth", cfg()), ("api-key", cfg_api_key())] {
        // Arrange
        let req = req_with_client_metadata(client_metadata_with_identity(), None);

        // Act
        let (wire, edits) = crate::translation_drop_metrics::assert_lane_ran_uncounted(
            crate::openai_responses::LANE,
            "client_fingerprint_stripped",
            || translate_declaring(&cfg, &req),
        );

        // Assert
        assert_eq!(
            wire["client_metadata"],
            client_metadata_with_identity(),
            "{surface}: {wire}"
        );
        assert!(
            fingerprint_strips(&edits).is_empty(),
            "{surface}: {edits:?}"
        );
    }
}

/// A Mantle request withholding both the system billing block and its
/// `client_metadata` counts one policy action, not two.
#[test]
fn a_mantle_request_withholding_two_fingerprint_surfaces_counts_once() {
    // Arrange
    let mut req = req_with_client_metadata(client_metadata_with_identity(), None);
    req.system = Some(SystemContent::Text(RESPONSES_FINGERPRINT.into()));
    let before = responses_fingerprint_strip_count();

    // Act
    let wire = translate_to_json(&cfg_bedrock_mantle(), &req);

    // Assert
    assert!(wire.get("client_metadata").is_none(), "{wire}");
    assert!(
        !wire.to_string().contains(RESPONSES_FINGERPRINT_TELL),
        "{wire}"
    );
    assert_eq!(responses_fingerprint_strip_count() - before, 1);
}
