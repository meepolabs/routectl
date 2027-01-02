//! `Debug` on the credential records keeps expiry, counts and presence
//! visible while every identity, scope and free-text value stays out.
//! Assertion messages name the row and the marker, never the formatted
//! text, so a failure does not print the values it guards.

use std::fmt::Debug;

use super::*;

const ACCESS: &str = "access-synthetic-marker-91a";
const REFRESH: &str = "refresh-synthetic-marker-91b";
const EMAIL: &str = "synthetic-email-marker@example.invalid";
const ACCOUNT: &str = "acct-synthetic-0001";
const SESSION: &str = "session-synthetic-marker-91c";
const PROJECT: &str = "projects/project-synthetic-marker-91d";
const SCOPE_A: &str = "scope-synthetic-marker:read";
const SCOPE_B: &str = "scope-synthetic-marker:write";
const TOKEN_TYPE: &str = "tokentype-synthetic-marker";
const SEAT_LABEL: &str = "seat-label-synthetic-marker";

const MARKERS: &[(&str, &str)] = &[
    ("access_token", ACCESS),
    ("refresh_token", REFRESH),
    ("email", EMAIL),
    ("account_id", ACCOUNT),
    ("session_id", SESSION),
    ("cloud_project_id", PROJECT),
    ("scope", "scope-synthetic-marker"),
    ("token_type", TOKEN_TYPE),
    ("seat_label", SEAT_LABEL),
];

const EXPIRES: u64 = 1_900_000_123;
const OBTAINED: u64 = 1_899_000_456;

fn populated_account() -> AccountInfo {
    AccountInfo {
        email: Some(EMAIL.into()),
        account_id: Some(ACCOUNT.into()),
    }
}

fn populated_record() -> TokenRecord {
    TokenRecord {
        access_token: SecretToken::new(ACCESS),
        refresh_token: SecretToken::new(REFRESH),
        token_type: TOKEN_TYPE.into(),
        expires_at_unix: EXPIRES,
        scopes: vec![SCOPE_A.into(), SCOPE_B.into()],
        account: populated_account(),
        obtained_at_unix: OBTAINED,
        session_id: Some(SESSION.into()),
        cloud_project_id: Some(PROJECT.into()),
    }
}

fn sparse_record() -> TokenRecord {
    TokenRecord {
        access_token: SecretToken::new(ACCESS),
        refresh_token: SecretToken::new(""),
        token_type: "Bearer".into(),
        expires_at_unix: EXPIRES,
        scopes: Vec::new(),
        account: AccountInfo::default(),
        obtained_at_unix: OBTAINED,
        session_id: None,
        cloud_project_id: None,
    }
}

fn labeled_file() -> CredentialsFile {
    let mut cf = CredentialsFile::empty();
    cf.upsert(&seat_key("anthropic", Some(SEAT_LABEL)), populated_record());
    cf.upsert("anthropic", sparse_record());
    cf
}

/// Both renderings of `value`: `{:?}` and `{:#?}`.
fn renderings(value: &impl Debug) -> [(&'static str, String); 2] {
    [
        ("normal", format!("{value:?}")),
        ("alternate", format!("{value:#?}")),
    ]
}

fn assert_no_marker(row: &str, mode: &str, text: &str) {
    for (name, marker) in MARKERS {
        assert!(
            !text.contains(marker),
            "row {row} ({mode}): the {name} marker is in the Debug text"
        );
    }
}

fn assert_shows(row: &str, mode: &str, text: &str, expected: &[&str]) {
    for want in expected {
        assert!(
            text.contains(want),
            "row {row} ({mode}): Debug text lacks `{want}`"
        );
    }
}

#[test]
fn account_info_debug_shows_presence_without_identity_values() {
    // Arrange
    let rows: [(&str, AccountInfo, &[&str]); 2] = [
        (
            "populated",
            populated_account(),
            &["AccountInfo", "email: true", "account_id: true"],
        ),
        (
            "absent",
            AccountInfo::default(),
            &["AccountInfo", "email: false", "account_id: false"],
        ),
    ];
    for (row, account, expected) in rows {
        // Act
        for (mode, text) in renderings(&account) {
            // Assert
            assert_no_marker(row, mode, &text);
            assert_shows(row, mode, &text, expected);
        }
    }
}

#[test]
fn token_record_debug_keeps_diagnostics_without_identifiers() {
    // Arrange
    let expires = format!("expires_at_unix: {EXPIRES}");
    let obtained = format!("obtained_at_unix: {OBTAINED}");
    let rows: [(&str, TokenRecord, Vec<&str>); 2] = [
        (
            "populated",
            populated_record(),
            vec![
                "access_token: true",
                "refresh_token: true",
                "scope_count: 2",
                "session_id: true",
                "cloud_project_id: true",
                "email: true",
                "account_id: true",
            ],
        ),
        (
            "sparse",
            sparse_record(),
            vec![
                "access_token: true",
                "refresh_token: false",
                "scope_count: 0",
                "session_id: false",
                "cloud_project_id: false",
                "email: false",
                "account_id: false",
            ],
        ),
    ];
    for (row, record, mut expected) in rows {
        expected.extend(["TokenRecord", "AccountInfo", &expires, &obtained]);
        // Act
        for (mode, text) in renderings(&record) {
            // Assert
            assert_no_marker(row, mode, &text);
            assert_shows(row, mode, &text, &expected);
        }
    }
}

#[test]
fn token_record_debug_labels_token_type_without_printing_it() {
    // Arrange
    let rows = [
        ("bearer", "Bearer", "token_type: \"Bearer\""),
        ("lowercase bearer", "bearer", "token_type: \"Bearer\""),
        ("other", TOKEN_TYPE, "token_type: \"[OTHER]\""),
    ];
    for (row, token_type, expected) in rows {
        let mut record = sparse_record();
        record.token_type = token_type.into();
        // Act
        for (mode, text) in renderings(&record) {
            // Assert
            assert_no_marker(row, mode, &text);
            assert_shows(row, mode, &text, &[expected]);
        }
    }
}

#[test]
fn credentials_file_debug_counts_seats_without_keys_or_records() {
    // Arrange
    let schema = format!("schema_version: {SCHEMA_VERSION}");
    let rows = [
        ("empty", CredentialsFile::empty(), "seat_count: 0"),
        ("labeled seat", labeled_file(), "seat_count: 2"),
    ];
    for (row, file, count) in rows {
        // Act
        for (mode, text) in renderings(&file) {
            // Assert
            assert_no_marker(row, mode, &text);
            assert_shows(row, mode, &text, &["CredentialsFile", &schema, count]);
            assert!(
                !text.contains("TokenRecord"),
                "row {row} ({mode}): a stored record is in the Debug text"
            );
        }
    }
}

#[test]
fn credentials_file_json_round_trip_keeps_every_field() {
    // Arrange
    let file = labeled_file();
    // Act
    let json = serde_json::to_string(&file).expect("serialize");
    let parsed: CredentialsFile = serde_json::from_str(&json).expect("parse");
    // Assert
    assert_eq!(parsed.schema_version, file.schema_version);
    assert!(
        parsed.providers == file.providers,
        "records differ after the round trip"
    );
    for (name, marker) in MARKERS {
        assert!(json.contains(marker), "JSON lacks the {name} marker");
    }
}
