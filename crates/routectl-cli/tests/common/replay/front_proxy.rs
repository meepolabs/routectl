//! Front-proxy reachability, derived from the MITM host pin.
//!
//! The MITM front is Anthropic-only PERMANENTLY, and that is a
//! structural limit rather than a coverage gap: the proxy's host and
//! upstream origin are one pair fixed in `routectl_cli::proxy::pin`, and
//! `listener_config` there is the only production constructor of the
//! listener inputs, because a forwarded full-scope claude.ai token must
//! never reach a non-Anthropic egress. No config key names either value. So every non-Anthropic front-proxy cell is
//! unreachable BY CONSTRUCTION and must be reported naming the pin,
//! never as a missing credential.
//!
//! The answer is DERIVED from the pin rather than from a hand-listed
//! exclusion set: widening or narrowing the pin moves the reachable set
//! automatically. The pin is read out of its source file by declaration
//! -- the same weld `lane::resolve_site_symbol` and
//! `tests/scrub_gate_provider_shapes.rs` use -- and cross-checked against
//! the compiled constant, so a moved or renamed pin fails loudly.
//!
//! Reading is FAIL-CLOSED in every direction. An unreadable source, an
//! absent constant, two competing declarations, a pinned host outside
//! the settled constraint, or an enforcer that no longer exists are all
//! errors rather than a default answer: a derivation that silently
//! defaulted would report a permanent structural limit as a coverage
//! gap, which is exactly the confusion this module exists to prevent.
//!
//! The textual parse is deliberately narrow rather than syntactic. `syn`
//! reaches this workspace only as a transitive proc-macro dependency
//! without its `full` feature, so item-level parsing would mean a new
//! direct dependency for a one-line declaration. Instead the scan strips
//! comments and string literals before matching and accepts the
//! declaration only at brace depth 0 with `const` as the line's first
//! token -- so a copy of the declaration text inside a block comment, a
//! raw string, or a nested `mod`/`fn` body cannot satisfy it. The tests
//! carry a negative control for each of those three shapes.

use std::fs;
use std::path::{Path, PathBuf};

use thiserror::Error;

use super::lane::{SymbolError, resolve_site_symbol, workspace_root};

/// Workspace-relative source that declares the pin and the constructor
/// enforcing it.
pub const MITM_PIN_SITE_PATH: &str = "crates/routectl-cli/src/proxy/pin.rs";

/// Name of the constant carrying the pinned host.
pub const MITM_PIN_CONST: &str = "MITM_HOST";

/// The only production constructor of the MITM listener inputs, whose
/// fixed host and origin make the limit structural. Named in every
/// unreachable reason so a reader can go read it.
pub const MITM_PIN_ENFORCER_SYMBOL: &str = "listener_config";

/// The host the pin is settled at, and the ingress reachable under it.
///
/// This pair is the SETTLED CONSTRAINT, not a heuristic: the front is
/// permanently Anthropic-only, so the mapping is stated once and any
/// other parsed pin is a loud [`PinError::PinHostUnexpected`] rather
/// than a guess derived from the new host's shape.
pub const SETTLED_PIN: (&str, &str) = ("api.anthropic.com", "anthropic");

/// Why the pin could not be derived from source. Every variant is a hard
/// failure: none of them has a safe default, because the safe-looking
/// default ("nothing is pinned") is the one answer that misreports a
/// structural limit as a gap.
#[derive(Debug, Error)]
pub enum PinError {
    /// The workspace root could not be located.
    #[error("cannot locate the workspace to read the MITM host pin: {0}")]
    WorkspaceUnavailable(#[source] SymbolError),
    /// The declaring source could not be read.
    #[error("cannot read {path} to derive the MITM host pin: {source}")]
    SourceUnreadable {
        /// The path that was read.
        path: String,
        /// The underlying io failure.
        #[source]
        source: std::io::Error,
    },
    /// The source carries no such constant. An empty parse result is a
    /// FAILED parse, never an empty pin.
    #[error(
        "{path} declares no `const {constant}`; the pin was renamed, moved, or \
         removed -- re-derive this weld rather than defaulting, because a \
         default would report a structural limit as a coverage gap"
    )]
    PinNotDeclared {
        /// The path that was searched.
        path: String,
        /// The constant that was looked for.
        constant: String,
    },
    /// The source declares the constant more than once, so no single
    /// declaration is the pin.
    #[error("{path} declares `const {constant}` {count} times; no single declaration is the pin")]
    PinAmbiguous {
        /// The path that was searched.
        path: String,
        /// The constant that was looked for.
        constant: String,
        /// How many declarations were found.
        count: usize,
    },
    /// The declaration parsed to an empty host.
    #[error("{path} declares `const {constant}` as an empty string, which pins nothing")]
    PinEmpty {
        /// The path that was searched.
        path: String,
        /// The constant that was looked for.
        constant: String,
    },
    /// The parsed pin is not the host this derivation was settled
    /// against. Deliberately an ERROR and not an all-unreachable answer:
    /// the pin being permanently `api.anthropic.com` is a settled
    /// constraint, so a different value means the constraint moved and
    /// the reachable set must be re-settled by a human -- guessing an
    /// ingress from the host's shape would quietly invent policy.
    #[error(
        "pinned host `{host}` is not the settled `{expected}`; the MITM host \
         constraint moved, so the front-proxy reachable set must be re-settled \
         rather than inferred from the new host"
    )]
    PinHostUnexpected {
        /// The host as declared.
        host: String,
        /// The host this derivation was settled against.
        expected: String,
    },
    /// The constructor enforcing the pin is gone, so the reason string
    /// would cite a symbol that no longer exists.
    #[error("cannot cite `{symbol}` as the pin's enforcer: {source}")]
    EnforcerUnresolved {
        /// The enforcer that was cited.
        symbol: String,
        /// Why the citation did not resolve.
        #[source]
        source: SymbolError,
    },
}

/// Whether a front-proxy cell for one ingress can exist at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reachability {
    /// The ingress speaks the pinned host's vendor dialect, so a
    /// front-proxy cell for it is reachable.
    Reachable,
    /// No front-proxy cell for this ingress can ever exist. The reason
    /// names the pin's enforcer and the pinned host, so a reader
    /// never mistakes it for a missing credential.
    Unreachable {
        /// Human-readable structural reason.
        reason: String,
    },
}

impl Reachability {
    /// Whether this is [`Reachability::Reachable`].
    pub const fn is_reachable(&self) -> bool {
        matches!(self, Self::Reachable)
    }

    /// The structural reason, or `None` when reachable.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Reachable => None,
            Self::Unreachable { reason } => Some(reason),
        }
    }
}

/// Absolute path of the source declaring the pin.
pub fn mitm_pin_site_path() -> Result<PathBuf, PinError> {
    let root = workspace_root().map_err(PinError::WorkspaceUnavailable)?;
    Ok(root.join(MITM_PIN_SITE_PATH))
}

/// The pinned MITM host, read out of the committed proxy source.
///
/// Also resolves [`MITM_PIN_ENFORCER_SYMBOL`] in the same file: the reason
/// strings cite that constructor, and citing a symbol that has since been
/// renamed would send a reader to nothing.
pub fn mitm_pinned_host() -> Result<String, PinError> {
    let path = mitm_pin_site_path()?;
    let host = mitm_pinned_host_at(&path)?;
    resolve_site_symbol(MITM_PIN_ENFORCER_SYMBOL, MITM_PIN_SITE_PATH).map_err(|source| {
        PinError::EnforcerUnresolved {
            symbol: MITM_PIN_ENFORCER_SYMBOL.to_string(),
            source,
        }
    })?;
    Ok(host)
}

/// The pinned MITM host, read out of the source at an explicit path.
pub fn mitm_pinned_host_at(path: &Path) -> Result<String, PinError> {
    let text = fs::read_to_string(path).map_err(|source| PinError::SourceUnreadable {
        path: path.display().to_string(),
        source,
    })?;
    parse_mitm_pinned_host(&text, &path.display().to_string())
}

/// Parse the pinned host out of Rust source: exactly one
/// `const <MITM_PIN_CONST>: &str = "<host>";` ITEM.
///
/// Non-code text is removed before matching and the declaration is
/// accepted only at brace depth 0 with `const` as the line's first
/// token, so a copy of the declaration inside a block comment, inside a
/// raw string, or inside a nested `mod`/`fn` body is not a declaration.
/// Two accepted matches stay a hard [`PinError::PinAmbiguous`].
pub fn parse_mitm_pinned_host(text: &str, path: &str) -> Result<String, PinError> {
    let hosts = top_level_pin_declarations(text);
    match hosts.len() {
        1 => {
            let host = hosts.into_iter().next().unwrap_or_default();
            if host.is_empty() {
                return Err(PinError::PinEmpty {
                    path: path.to_string(),
                    constant: MITM_PIN_CONST.to_string(),
                });
            }
            Ok(host)
        }
        0 => Err(PinError::PinNotDeclared {
            path: path.to_string(),
            constant: MITM_PIN_CONST.to_string(),
        }),
        count => Err(PinError::PinAmbiguous {
            path: path.to_string(),
            constant: MITM_PIN_CONST.to_string(),
            count,
        }),
    }
}

/// Every host literal declared by a top-level `const <MITM_PIN_CONST>`
/// item. Walks the source once, tracking comment / string state and
/// brace depth so only real top-level items are considered.
fn top_level_pin_declarations(text: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    let mut depth: i32 = 0;
    for line in strip_non_code(text).lines() {
        let opens = line.matches('{').count() as i32;
        let closes = line.matches('}').count() as i32;
        if let Some(host) = declared_host(line).filter(|_| depth == 0) {
            hosts.push(host);
        }
        depth = (depth + opens - closes).max(0);
    }
    hosts
}

/// The source with block comments and line comments removed and string
/// literals reduced to a brace-free, newline-free single-line form,
/// newlines otherwise preserved so line structure survives.
///
/// Neutralizing literal bodies is what makes the depth walk trustworthy:
/// a brace, a newline, or a comment opener inside a string would
/// otherwise desync it. A host literal survives intact because a host
/// contains none of the neutralized characters.
fn strip_non_code(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut block_depth: u32 = 0;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if block_depth > 0 {
            if bytes[i..].starts_with(b"/*") {
                block_depth += 1;
                i += 2;
                continue;
            }
            if bytes[i..].starts_with(b"*/") {
                block_depth -= 1;
                i += 2;
                continue;
            }
            if c == '\n' {
                out.push('\n');
            }
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            block_depth = 1;
            i += 2;
            continue;
        }
        if bytes[i..].starts_with(b"//") {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if let Some((literal, next)) = read_string_literal(text, i) {
            out.push('"');
            out.extend(literal.chars().filter(|ch| !NEUTRALIZED.contains(ch)));
            out.push('"');
            i = next;
            continue;
        }
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Characters dropped from a string-literal body so the body can never
/// desync the brace walk or forge a second line. A host contains none of
/// them, so the pin's own literal survives this filter unchanged.
const NEUTRALIZED: &[char] = &['{', '}', '\n', '\r', '"', '/', '*'];

/// Read a (raw or plain) string literal starting at `at`, returning its
/// BODY and the byte index just past the closing quote.
///
/// Raw strings are read by hash count so an embedded `"` or `\` cannot
/// end them early; plain strings honour backslash escapes.
fn read_string_literal(text: &str, at: usize) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let mut i = at;
    if bytes[i] == b'r' {
        let mut hashes = 0;
        let mut j = i + 1;
        while j < bytes.len() && bytes[j] == b'#' {
            hashes += 1;
            j += 1;
        }
        if j < bytes.len() && bytes[j] == b'"' {
            let terminator = format!("\"{}", "#".repeat(hashes));
            let body_start = j + 1;
            let end = text[body_start..].find(&terminator)? + body_start;
            return Some((text[body_start..end].to_string(), end + terminator.len()));
        }
        return None;
    }
    if bytes[i] != b'"' {
        return None;
    }
    i += 1;
    let body_start = i;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some((text[body_start..i].to_string(), i + 1)),
            _ => i += 1,
        }
    }
    None
}

/// The string literal a single top-level code line declares for the pin,
/// if the line IS that declaration. `const` must be the line's first
/// token: `pub` is tolerated ahead of it, nothing else is.
fn declared_host(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    let rest = trimmed
        .strip_prefix("pub const ")
        .or_else(|| trimmed.strip_prefix("const "))?;
    let rest = rest.strip_prefix(MITM_PIN_CONST)?;
    let rest = rest.trim_start().strip_prefix(':')?;
    let (_, literal) = rest.split_once('=')?;
    let literal = literal.trim_start().strip_prefix('"')?;
    let (host, _) = literal.split_once('"')?;
    Some(host.to_string())
}

/// Whether a front-proxy cell for `ingress` is reachable, derived from
/// the committed pin.
pub fn front_proxy_reachability(ingress: &str) -> Result<Reachability, PinError> {
    let host = mitm_pinned_host()?;
    reachability_for_pin(ingress, &host)
}

/// Whether a front-proxy cell for `ingress` is reachable under an
/// explicitly supplied pin.
///
/// Keyed on the pin, and fail-closed on anything but the settled one:
/// under [`SETTLED_PIN`] exactly its ingress is reachable, and any other
/// pinned host is [`PinError::PinHostUnexpected`]. An unrecognised pin
/// must never resolve to "everything unreachable" -- that answer is
/// indistinguishable from a correct verdict while actually meaning the
/// constraint moved out from under this derivation.
pub fn reachability_for_pin(ingress: &str, pinned_host: &str) -> Result<Reachability, PinError> {
    let (expected_host, reachable_ingress) = SETTLED_PIN;
    if pinned_host != expected_host {
        return Err(PinError::PinHostUnexpected {
            host: pinned_host.to_string(),
            expected: expected_host.to_string(),
        });
    }
    if ingress == reachable_ingress {
        return Ok(Reachability::Reachable);
    }
    Ok(Reachability::Unreachable {
        reason: format!(
            "front proxy is structurally {reachable_ingress}-only: \
             {MITM_PIN_ENFORCER_SYMBOL} in {MITM_PIN_SITE_PATH} pins both the MITM \
             upstream origin and host to {pinned_host}, so no `{ingress}` \
             front-proxy cell can exist -- this is a permanent limit, not a \
             missing credential"
        ),
    })
}
