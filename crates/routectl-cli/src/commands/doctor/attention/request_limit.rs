//! The needs-attention item for a model whose request limit keeps holding
//! back requests no other model picks up: when it is listed, and its words.

use routectl_router::{RequestLimitPlace, RequestLimitStatus};

use super::{AttentionItem, AttentionKind, Draft, HELD_BACK_IN_MINUTES};
use crate::commands::seat_report::safe;

#[cfg(test)]
#[path = "request_limit_tests.rs"]
mod tests;

const CAUSE: &str = "Request limit reached, more requests held back than let through";

pub(super) fn request_limit_item(limit: &RequestLimitStatus) -> Option<AttentionItem> {
    let is_holding = limit.minutes_held >= HELD_BACK_IN_MINUTES && limit.held > limit.let_through;
    is_holding.then(|| {
        Draft {
            cause: CAUSE.to_string(),
            raw_token: format!(
                "rate_limited (held={}, let_through={})",
                limit.held, limit.let_through
            ),
            remediation: Some(remediation(&limit.place)),
            ..Draft::for_subject(
                AttentionKind::RequestLimitReached,
                &limit.model,
                &limit.model,
            )
        }
        .finish()
    })
}

fn remediation(place: &RequestLimitPlace) -> String {
    let owner = match place {
        RequestLimitPlace::ProviderEntry(entry) => format!(" of provider entry `{}`", safe(entry)),
        RequestLimitPlace::Pool(pool) => format!(" of pool `{}`", safe(pool)),
        RequestLimitPlace::Several => String::new(),
    };
    format!("raise `rpm_limit`{owner} in the config, or use an alias with a fallback model")
}
