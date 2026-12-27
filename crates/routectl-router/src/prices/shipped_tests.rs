//! The embedded release table: it validates, it is already in canonical
//! form, and the accessor parses it once.

use std::collections::BTreeSet;

use super::shipped::SHIPPED_JSON;
use super::{parse_and_validate, shipped_model_id, shipped_table};

#[test]
fn the_shipped_table_validates_and_prices_at_least_one_model() {
    let table = parse_and_validate(SHIPPED_JSON.as_bytes()).expect("shipped table validates");

    assert!(table.provider_count() >= 1);
    assert!(table.model_count() >= 1);
}

#[test]
fn the_shipped_table_is_byte_identical_to_its_canonical_form() {
    let table = parse_and_validate(SHIPPED_JSON.as_bytes()).expect("shipped table validates");

    let canonical = table.to_canonical_json().expect("serializes");

    assert!(
        canonical == SHIPPED_JSON.as_bytes(),
        "the shipped file is not the pretty-printed, sorted output of the refresh"
    );
}

#[test]
fn the_accessor_returns_one_parse_of_the_embedded_table() {
    let expected = parse_and_validate(SHIPPED_JSON.as_bytes()).expect("shipped table validates");

    let first = shipped_table().expect("accessor yields the table");
    let second = shipped_table().expect("accessor yields the table");

    assert_eq!(first, &expected);
    assert!(std::ptr::eq(first, second), "the table was parsed twice");
}

#[test]
fn every_listed_model_id_is_found_and_nothing_else_is() {
    let table: serde_json::Value = serde_json::from_str(SHIPPED_JSON).expect("JSON");
    let ids = |list: &serde_json::Value| -> BTreeSet<String> {
        let items = list.as_array().expect("a list").iter();
        items
            .map(|item| item["id"].as_str().expect("an id").to_owned())
            .collect()
    };
    let providers = table["providers"].as_array().expect("a list");
    let models: BTreeSet<String> = providers.iter().flat_map(|p| ids(&p["models"])).collect();
    let provider_only: Vec<String> = ids(&table["providers"])
        .difference(&models)
        .cloned()
        .collect();
    assert!(models.len() > 1000 && !provider_only.is_empty());

    for id in &models {
        let found = shipped_model_id(id).unwrap_or_else(|| panic!("{id} is listed"));
        assert_eq!(found, id);
    }

    let near = [
        "",
        "claude-fable",
        "Claude-Fable-5",
        "claude-fable-5 ",
        "acme-internal-7",
    ];
    // Text of the table from one model's id to the end of the next name.
    let across = "MiniMax-M1\",\n          \"input";
    assert!(SHIPPED_JSON.contains(&format!("\"{across}\"")));
    let across = across.to_owned();
    let escaped = [
        "claude-fable-5\",",
        "claude-fable-5\\",
        "claude-fable-5\n",
        across.as_str(),
    ];
    let provider_only = provider_only.iter().map(String::as_str);
    for id in near.into_iter().chain(escaped).chain(provider_only) {
        assert_eq!(shipped_model_id(id), None, "{id:?}");
    }
}
