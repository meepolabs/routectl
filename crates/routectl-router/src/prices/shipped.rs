//! The price table embedded in this build: the lowest price layer, under
//! any refreshed copy.

use std::sync::OnceLock;

use super::{PriceTable, parse_and_validate};

/// The canonical table generated for this release.
pub(super) const SHIPPED_JSON: &str = include_str!("../prices_shipped.json");

/// The table shipped with this build, parsed on first use and kept for the
/// life of the process. `None` only if the embedded bytes do not validate,
/// which the crate's tests rule out for every build they pass on; the
/// failure is logged once at ERROR, with the parser's fixed-text reason.
pub fn shipped_table() -> Option<&'static PriceTable> {
    static TABLE: OnceLock<Option<PriceTable>> = OnceLock::new();
    TABLE
        .get_or_init(|| {
            parse_and_validate(SHIPPED_JSON.as_bytes())
                .inspect_err(|e| {
                    tracing::error!(error = %e, "shipped price table refused; no shipped prices");
                })
                .ok()
        })
        .as_ref()
}

/// What stands before a model's id in [`SHIPPED_JSON`], which is canonical:
/// one member per line, a provider's id indented less.
const MODEL_ID_LINE: &str = "\n          \"id\": \"";

/// The shipped table's own copy of the model id `id`, when it lists `id`
/// exactly under any provider: a public name, never the caller's bytes.
/// Searches the embedded text, so it neither parses the table nor allocates
/// more than the text it looks for.
pub fn shipped_model_id(id: &str) -> Option<&'static str> {
    // Text JSON escapes would not stand in the table as it is.
    if id.contains(|c: char| c == '"' || c == '\\' || c.is_control()) {
        return None;
    }
    let line = format!("{MODEL_ID_LINE}{id}\"");
    let start = SHIPPED_JSON.find(&line)?.checked_add(MODEL_ID_LINE.len())?;
    SHIPPED_JSON.get(start..start.checked_add(id.len())?)
}
