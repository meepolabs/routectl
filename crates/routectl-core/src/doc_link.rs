//! Links from printed messages to the documentation of the release that
//! printed them.

/// Expands to the literal `https://github.com/meepolabs/routectl/blob/v<version>/docs/<file>#<anchor>`
/// for the calling crate's version; `anchor` is GitHub's anchor for one
/// ASCII heading in `docs/<file>`, which a test resolves for every call.
#[macro_export]
macro_rules! doc_link {
    ($file:literal, $anchor:literal $(,)?) => {
        concat!(
            "https://github.com/meepolabs/routectl/blob/v",
            env!("CARGO_PKG_VERSION"),
            "/docs/",
            $file,
            "#",
            $anchor
        )
    };
}

#[cfg(test)]
#[path = "doc_link_tests.rs"]
mod doc_link_tests;
