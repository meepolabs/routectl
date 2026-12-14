//! The operator's own value for a client-identity body key an egress
//! withholds from a third-party upstream (Bedrock's `metadata`, the Bedrock
//! Mantle Responses `client_metadata`).
//!
//! The merged `provider_extras` can hold the client's value deep-merged
//! under the operator's `payload_extras` value, so the merged value is never
//! what ships. What ships is the operator layer the dispatch step recorded,
//! cut down to what the merged value still carries, and every member outside
//! it is declared removed.

use std::collections::BTreeSet;

use serde_json::Value;

use routectl_core::ChatRequest;
use routectl_core::wire_check::{EditKind, EditSite, WILDCARD_SEGMENT};

/// The operator's own value of the top-level `key`: the `payload_extras`
/// value the dispatch layer recorded, cut down to what the attempt's merged
/// `provider_extras` still carries. An object keeps only the operator
/// members (at any depth) the merged value still holds unchanged, and any
/// other value ships only when the merged value equals it. A dispatch-time
/// revert or strip of an operator member is therefore never undone here,
/// and no client member is read.
pub fn operator_value(req: &ChatRequest, key: &str) -> Option<Value> {
    let operator = req
        .routectl_internal
        .operator_payload_extras
        .as_deref()?
        .get(key)?;
    retained_operator_value(operator, merged_value(req, key)?)
}

/// `operator` restricted to what `merged` still carries. An operator object
/// whose every member is gone yields nothing; an operator that configured
/// an empty object keeps it.
pub fn retained_operator_value(operator: &Value, merged: &Value) -> Option<Value> {
    match (operator, merged) {
        (Value::Object(operator), Value::Object(_)) if operator.is_empty() => {
            Some(Value::Object(serde_json::Map::new()))
        }
        (Value::Object(operator), Value::Object(merged)) => {
            let kept: serde_json::Map<String, Value> = operator
                .iter()
                .filter_map(|(key, value)| {
                    retained_operator_value(value, merged.get(key)?).map(|v| (key.clone(), v))
                })
                .collect();
            (!kept.is_empty()).then_some(Value::Object(kept))
        }
        _ => (operator == merged).then(|| operator.clone()),
    }
}

/// Whether withholding the request's `key` in favour of `operator` removes
/// anything the client contributed: the merged value exists and is not
/// exactly the operator's.
pub fn client_value_differs(req: &ChatRequest, key: &str, operator: Option<&Value>) -> bool {
    merged_value(req, key).is_some_and(|merged| Some(merged) != operator)
}

/// Declare the client value of the top-level `key` a seam withheld before
/// shipping `operator` in its place. With nothing restored the whole value
/// is gone; with an operator object restored, each merged member outside it
/// is, at its own depth (every key under a client-keyed object renders
/// masked). A changed member or a changed shape is the dispatch layer's
/// Rewrite. A `key` that is not token-shaped is left undeclared.
pub fn declare_client_value_strip(req: &ChatRequest, key: &str, operator: Option<&Value>) {
    let Some(tap) = crate::wire_declare::tap(req) else {
        return;
    };
    let Some(merged) = merged_value(req, key) else {
        return;
    };
    let Some(root) = crate::wire_declare::member_pointer("", key) else {
        return;
    };
    let mut paths = BTreeSet::new();
    match operator {
        None => {
            paths.insert(root);
        }
        Some(operator) => collect_withheld_members(merged, operator, &root, &mut paths),
    }
    for path in paths {
        crate::wire_declare::declare(
            tap,
            EditSite::ClientFingerprintStrip,
            path,
            EditKind::Remove,
        );
    }
}

/// The masked pointer of each `merged` member, under `parent`, that
/// `shipped` lacks. Descends only where both sides hold an object.
fn collect_withheld_members(
    merged: &Value,
    shipped: &Value,
    parent: &str,
    out: &mut BTreeSet<String>,
) {
    let (Value::Object(merged), Value::Object(shipped)) = (merged, shipped) else {
        return;
    };
    let path = format!("{parent}/{WILDCARD_SEGMENT}");
    for (key, value) in merged {
        match shipped.get(key) {
            None => {
                out.insert(path.clone());
            }
            Some(kept) => collect_withheld_members(value, kept, &path, out),
        }
    }
}

fn merged_value<'r>(req: &'r ChatRequest, key: &str) -> Option<&'r Value> {
    req.provider_extras
        .as_ref()
        .and_then(|extras| extras.get(key))
}
