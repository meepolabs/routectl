//! Shared fixture builders for the price-table tests.

use serde_json::{Value, json};

use super::shipped_table;

/// One priced model row, so a table built around it is never empty.
pub(super) fn priced_model(id: &str) -> Value {
    json!({ "id": id, "input": 1.0, "output": 2.0 })
}

/// A canonical table with `providers`, dated 2026-11-01.
pub(super) fn table(providers: Value) -> Value {
    json!({
        "schema_version": 1,
        "generated_at": "2026-11-01",
        "providers": providers,
    })
}

/// A canonical table with one provider holding `models`.
pub(super) fn one_provider(models: Value) -> Value {
    table(json!([{ "id": "acme", "models": models }]))
}

/// The first id the shipped table lists under `provider` that starts with
/// `prefix` and has an input price, so a test over real rows names no model
/// the next regeneration can drop.
pub(super) fn shipped_id(provider: &str, prefix: &str) -> &'static str {
    shipped_table()
        .and_then(|table| table.provider(provider))
        .and_then(|listed| {
            let mut priced = listed.models.iter();
            priced.find(|(id, row)| id.starts_with(prefix) && row.input_per_mtok.is_some())
        })
        .map_or_else(
            || panic!("the shipped table prices a {prefix} model of {provider}"),
            |(id, _)| id.as_str(),
        )
}

pub(super) fn bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("fixture serializes")
}
