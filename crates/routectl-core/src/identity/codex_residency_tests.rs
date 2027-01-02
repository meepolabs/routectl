use routectl_testkit::jwt::unsigned_jwt;
use serde_json::json;

use super::{AUTH_CLAIMS, login_residency};

#[test]
fn the_region_is_the_first_claim_that_names_one() {
    let (longest, too_long) = ("a".repeat(64), "a".repeat(65));
    let rows = [
        ("data", json!({"chatgpt_data_residency": "eu"}), Some("eu")),
        (
            "compute",
            json!({"chatgpt_compute_residency": "jp"}),
            Some("jp"),
        ),
        (
            "both",
            json!({"chatgpt_data_residency": "eu", "chatgpt_compute_residency": "jp"}),
            Some("eu"),
        ),
        (
            "empty data",
            json!({"chatgpt_data_residency": "", "chatgpt_compute_residency": "jp"}),
            Some("jp"),
        ),
        (
            "blank data",
            json!({"chatgpt_data_residency": " \t", "chatgpt_compute_residency": "jp"}),
            Some("jp"),
        ),
        (
            "number data",
            json!({"chatgpt_data_residency": 7, "chatgpt_compute_residency": "jp"}),
            Some("jp"),
        ),
        (
            "null data",
            json!({"chatgpt_data_residency": null, "chatgpt_compute_residency": "jp"}),
            Some("jp"),
        ),
        (
            "surrounding blanks",
            json!({"chatgpt_data_residency": " eu\n"}),
            Some("eu"),
        ),
        ("neither", json!({"chatgpt_account_id": "acct"}), None),
        (
            "both unusable",
            json!({"chatgpt_data_residency": [], "chatgpt_compute_residency": ""}),
            None,
        ),
        (
            "control character",
            json!({"chatgpt_data_residency": "e\r\nu"}),
            None,
        ),
        (
            "every kind of character",
            json!({"chatgpt_data_residency": "eu_West-1"}),
            Some("eu_West-1"),
        ),
        (
            "64 bytes",
            json!({"chatgpt_data_residency": longest}),
            Some(longest.as_str()),
        ),
        (
            "65 bytes",
            json!({"chatgpt_data_residency": too_long}),
            None,
        ),
        (
            "not ASCII",
            json!({"chatgpt_data_residency": "r\u{e9}gion"}),
            None,
        ),
        ("a list", json!({"chatgpt_data_residency": "eu, us"}), None),
        (
            "inner tab",
            json!({"chatgpt_data_residency": "eu\tus"}),
            None,
        ),
        (
            "unacceptable data beside a compute region",
            json!({"chatgpt_data_residency": "eu, us", "chatgpt_compute_residency": "jp"}),
            None,
        ),
        ("claims not an object", json!("eu"), None),
    ];
    for (name, auth, expected) in rows {
        let token = unsigned_jwt(&json!({ AUTH_CLAIMS: auth }));

        let region = login_residency(&token);

        assert_eq!(
            region.as_ref().map(|v| v.to_str().expect("ASCII")),
            expected,
            "{name}"
        );
    }
}

#[test]
fn a_token_without_readable_claims_names_no_region() {
    let rows = [
        ("empty", String::new()),
        ("opaque", "opaque-token".to_string()),
        ("payload not base64url", "h.*.s".to_string()),
        ("payload not JSON", "h.bm90IGpzb24.s".to_string()),
        (
            "claims outside the auth object",
            unsigned_jwt(&json!({"chatgpt_data_residency": "eu"})),
        ),
    ];
    for (name, token) in rows {
        assert!(login_residency(&token).is_none(), "{name}");
    }
}
