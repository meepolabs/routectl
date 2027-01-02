//! Shared redaction + token lift for AWS/Bedrock upstream error envelopes.
//!
//! The native Bedrock lane (`bedrock/mod.rs`), the anthropic-api mantle lift
//! (`anthropic_api/mod.rs`), and both OpenAI readers (`openai_compat` /
//! `openai_responses`, when an AWS mantle upstream returns a flat AWS
//! envelope instead of the native error shape) all receive AWS error bodies.
//! A 403 AccessDenied body names the caller principal ARN, the account id,
//! and the resource ARN; none of that may reach a log line or a
//! client-facing message. The single classifier here is the one source every
//! lane derives from, so the client path and the log path cannot drift on
//! what a 403 exposes.
//!
//! Gated on `anthropic-api` OR `bedrock` OR either OpenAI feature
//! (crate-level, NOT bedrock-only) so every lean build that can front a
//! mantle upstream lifts + redacts AWS error bodies without linking the AWS
//! SDK.

use std::sync::atomic::{AtomicU64, Ordering};

use std::borrow::Cow;

use reqwest::header::HeaderMap;
use routectl_core::{ParsedErrorBody, UpstreamBody, UpstreamReason, sanitize_for_log};
use serde_json::Value;

/// Lift AWS/Bedrock error-envelope tokens from an already-parsed error body,
/// used when the native error shape (Anthropic `error.type`, OpenAI
/// `error.type` / `error.code`) is absent. The AWS envelope is flat
/// (`{"__type": "...", "code": "...", "message": "..."}`) rather than the
/// nested `{"error": {...}}` the first-party APIs use, so a mantle 403/429
/// would otherwise carry no classifier token.
///
/// `__type` is frequently namespaced
/// (`"com.amazonaws.bedrock#ThrottlingException"`); the classifier and logs
/// want the bare exception name, so everything up to and including the final
/// `#` is stripped. Returns `(upstream_type, upstream_code)`: `__type`
/// (namespace-stripped) becomes the type, a top-level `code` becomes the
/// code. Best-effort -- `(None, None)` when the body was not JSON or carried
/// neither token. These are top-level keys, so the lift is inert on a native
/// nested `{"error": {...}}` body and never overrides a first-party
/// classifier.
///
/// Both tokens are surfaced verbatim to a client-facing `error.type` /
/// `error.code` past the 403 body scrub, so each is bounded at the lift
/// boundary ([`is_bounded_aws_token`]): a token carrying an ARN, account id,
/// or free-form body text (spaces, slashes, oversize) lifts as `None` and
/// never smuggles principal material through a field the scrub does not
/// touch. Enforcing it here covers every lane (native, mantle, both OpenAI
/// readers) from one place.
pub fn lift_aws_error_tokens(parsed: Option<&Value>) -> (Option<String>, Option<String>) {
    let Some(v) = parsed else {
        return (None, None);
    };
    let upstream_type = v
        .get("__type")
        .and_then(Value::as_str)
        .filter(|raw| is_bounded_aws_token(raw))
        .map(|raw| strip_aws_namespace(raw).to_string());
    let upstream_code = v
        .get("code")
        .and_then(Value::as_str)
        .filter(|raw| is_bounded_aws_token(raw))
        .map(str::to_string);
    (upstream_type, upstream_code)
}

/// Upper bound on a lifted AWS TYPE/CODE token surfaced verbatim to a
/// client-facing error field. Real AWS exception names and codes -- even
/// fully namespaced (`com.amazonaws.bedrock#ThrottlingException`) -- sit far
/// under this; the cap only bounds an adversarial or buggy upstream.
const MAX_AWS_TOKEN_LEN: usize = 128;

/// True when `token` is safe to lift verbatim into a client-facing
/// `error.type` / `error.code`: non-empty, within the length cap, and drawn
/// from the token-shaped charset real AWS exception names and codes use
/// (ASCII alphanumeric plus the namespace punctuation `.`, `#`, and the
/// name punctuation `_`, `-`). A token failing this bound carries body text,
/// an ARN (slashes, spaces), or an oversized blob smuggled through `__type`
/// / `code`, so it lifts as `None` and never reaches a client-facing field
/// past the 403 scrub. Applied to the RAW value (before namespace strip) so
/// the legitimate namespaced form still passes.
fn is_bounded_aws_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_AWS_TOKEN_LEN
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'#' | b'_' | b'-'))
}

/// Length of an AWS account id: a run this long is treated as one.
const ACCOUNT_ID_DIGITS: usize = 12;

/// True when `text` holds a run of at least [`ACCOUNT_ID_DIGITS`] ASCII
/// digits, the shape of an AWS account id.
fn has_account_id_run(text: &str) -> bool {
    let mut run = 0;
    text.bytes().any(|b| {
        run = if b.is_ascii_digit() { run + 1 } else { 0 };
        run >= ACCOUNT_ID_DIGITS
    })
}

/// True when `text` names an AWS principal or account, by the rules of
/// [`routectl_core::names_aws_principal`], the same rules the client envelope
/// scrub redacts by. Run it over decoded strings, never raw JSON text.
pub fn names_aws_principal(text: &str) -> bool {
    routectl_core::names_aws_principal(text)
}

/// True when `token` may reach a client-facing `error.type` / `error.code`
/// or correlation id: non-empty, at most 128 bytes, only ASCII alphanumerics
/// and `.`, `#`, `_`, `-`, and free of an account-id-shaped digit run.
pub fn is_client_safe_token(token: &str) -> bool {
    is_bounded_aws_token(token) && !has_account_id_run(token)
}

/// Strip an AWS namespace prefix from an exception token:
/// `"com.amazonaws.bedrock#ThrottlingException"` -> `"ThrottlingException"`.
/// A token with no `#` is returned unchanged.
///
/// The canonical reduction every `__type` / `x-amzn-errortype` consumer runs
/// before comparing against a bare exception name. Crate-private: downstream
/// crates gate through [`aws_exception_type_is`] rather than reducing by hand.
fn strip_aws_namespace(raw: &str) -> &str {
    raw.rsplit_once('#').map_or(raw, |(_, bare)| bare)
}

/// True when `raw` and `expected` name the same AWS exception, whichever of
/// them arrives bare and whichever namespaced
/// (`com.amazon.coral.validate#ValidationException`).
///
/// The canonical comparison for any consumer gating on an AWS exception
/// discriminator: an exact `==` against a bare name silently misses the
/// namespaced wire form, and a `contains` match accepts an unrelated
/// exception whose name merely embeds the target. BOTH operands are
/// namespace-reduced, so a caller holding a namespaced constant gets the same
/// verdict as one holding the bare name.
pub fn aws_exception_type_is(raw: &str, expected: &str) -> bool {
    strip_aws_namespace(raw) == strip_aws_namespace(expected)
}

/// The bare AWS exception name a Bedrock request-validation 400 carries in
/// its discriminator (body `__type` or the `x-amzn-errortype` header). Single
/// source of truth for every consumer gating on a validation rejection, so
/// the token cannot drift between the provider lift and the capability
/// matcher.
pub const VALIDATION_EXCEPTION_TYPE: &str = "ValidationException";

/// The response header AWS/Bedrock uses to carry the exception
/// discriminator when the error body is the flat minimal `{"message":...}`
/// shape that omits the `__type` key. Compared case-insensitively by
/// [`HeaderMap`], so the lowercase form matches the wire's mixed case.
const AWS_ERROR_TYPE_HEADER: &str = "x-amzn-errortype";

/// Outcome of lifting the AWS exception discriminator from response
/// headers. The unusable variants are reason-labeled so the native lane
/// can surface a bounded WARN when the header fallback yields no
/// discriminator -- a stripped, duplicated, or garbled value stays
/// visible instead of silently degrading to a non-attributed rejection.
#[cfg_attr(not(feature = "bedrock"), allow(dead_code))]
pub enum ErrorTypeHeaderLift {
    Lifted(String),
    Missing,
    Invalid,
    Ambiguous,
    Conflict,
}

impl ErrorTypeHeaderLift {
    /// The bounded reason label for an unusable lift, or `None` when a
    /// token was lifted. Only this fixed label ever reaches a log line --
    /// never the raw header value. Shares its label set with the bounded
    /// counter slots ([`ERROR_TYPE_HEADER_UNUSABLE_REASONS`]) so the WARN
    /// label and the counter key cannot drift.
    #[cfg_attr(not(feature = "bedrock"), allow(dead_code))]
    pub const fn unusable_reason(&self) -> Option<&'static str> {
        match self {
            Self::Lifted(_) => None,
            Self::Missing => Some(ERROR_TYPE_HEADER_UNUSABLE_REASONS[0]),
            Self::Invalid => Some(ERROR_TYPE_HEADER_UNUSABLE_REASONS[1]),
            Self::Ambiguous => Some(ERROR_TYPE_HEADER_UNUSABLE_REASONS[2]),
            Self::Conflict => Some(ERROR_TYPE_HEADER_UNUSABLE_REASONS[3]),
        }
    }
}

/// The fixed reason labels for an unusable `x-amzn-errortype` lift, in the
/// same slot order as [`ERROR_TYPE_HEADER_UNUSABLE_COUNTS`]. Single source
/// of truth for both the WARN label and the counter key.
#[cfg_attr(not(feature = "bedrock"), allow(dead_code))]
const ERROR_TYPE_HEADER_UNUSABLE_REASONS: [&str; 4] =
    ["missing", "invalid", "ambiguous", "conflict"];

/// Bounded fixed-cardinality counters for the unusable-header path, one slot
/// per reason label above. The reason-labeled WARN alone leaves the RATE
/// invisible; a rising slot means a stripped, garbled, duplicated, or
/// proxy-merged discriminator is arriving on the native lane and the
/// capability matcher is losing its gate token -- visible drift instead of a
/// silent non-attributed rejection. Keyed ONLY by the fixed labels (no
/// unbounded dimension); mirrors the router's
/// `bedrock_validation_unmatched_total`.
#[cfg_attr(not(feature = "bedrock"), allow(dead_code))]
static ERROR_TYPE_HEADER_UNUSABLE_COUNTS: [AtomicU64; 4] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

#[cfg_attr(not(feature = "bedrock"), allow(dead_code))]
fn error_type_header_unusable_index(reason: &str) -> Option<usize> {
    ERROR_TYPE_HEADER_UNUSABLE_REASONS
        .iter()
        .position(|label| *label == reason)
}

/// Bump the bounded counter slot for an unusable-header reason label,
/// incremented alongside the native lane's reason-labeled WARN. A no-op for
/// any label outside the fixed set (the lift never produces one).
#[cfg_attr(not(feature = "bedrock"), allow(dead_code))]
pub fn incr_error_type_header_unusable(reason: &str) {
    if let Some(index) = error_type_header_unusable_index(reason) {
        ERROR_TYPE_HEADER_UNUSABLE_COUNTS[index].fetch_add(1, Ordering::Relaxed);
    }
}

/// Read the cumulative unusable-header count for `reason`, or 0 for an
/// unknown label. Test-visible accessor mirroring the router metrics readers.
#[cfg(test)]
pub fn error_type_header_unusable_count(reason: &str) -> u64 {
    error_type_header_unusable_index(reason).map_or(0, |index| {
        ERROR_TYPE_HEADER_UNUSABLE_COUNTS[index].load(Ordering::Relaxed)
    })
}

/// Classify the `x-amzn-errortype` response header into a lifted
/// discriminator or a reason-labeled failure. A single unambiguous value
/// is REQUIRED: zero entries are `Missing`, repeated identical entries are
/// `Ambiguous`, and differing entries are `Conflict` -- all fail closed so
/// a tampered or proxy-merged header can never seed a false classifier.
///
/// The single value is split at the FIRST `:` (the delimiter before the
/// coral URL tail the wire appends, distinct from the body lift's `#`
/// namespace delimiter); the head is validated through the same bounded
/// token path as the body lift ([`is_bounded_aws_token`] +
/// [`strip_aws_namespace`]) so only a bounded exception name -- never the
/// URL tail, an oversized blob, or non-token bytes -- survives.
#[cfg_attr(not(feature = "bedrock"), allow(dead_code))]
pub fn classify_aws_error_type_header(headers: &HeaderMap) -> ErrorTypeHeaderLift {
    let mut values = headers.get_all(AWS_ERROR_TYPE_HEADER).iter();
    let Some(first) = values.next() else {
        return ErrorTypeHeaderLift::Missing;
    };
    let Ok(first_str) = first.to_str() else {
        return ErrorTypeHeaderLift::Invalid;
    };
    let mut duplicate = false;
    for other in values {
        match other.to_str() {
            Ok(s) if s == first_str => duplicate = true,
            // A differing (or non-UTF8, hence non-comparable) second value
            // makes the discriminator ambiguous in intent: fail closed.
            _ => return ErrorTypeHeaderLift::Conflict,
        }
    }
    if duplicate {
        return ErrorTypeHeaderLift::Ambiguous;
    }
    let head = first_str
        .split_once(':')
        .map_or(first_str, |(head, _)| head);
    if is_bounded_aws_token(head) {
        ErrorTypeHeaderLift::Lifted(strip_aws_namespace(head).to_string())
    } else {
        ErrorTypeHeaderLift::Invalid
    }
}

/// Whether a request-fault (400/422) body may be carried RAW (byte-capped)
/// into [`routectl_core::Error::Upstream`]'s `body` for the capability
/// matcher to read, versus collapsed to the short sanitized excerpt.
///
/// True ONLY for the flat AWS envelope shape the matcher reads -- a
/// top-level `__type` (via [`lift_aws_error_tokens`]) and/or a top-level
/// string `message` -- read from the body's capped parse. Any other 400/422
/// shape returns false: a NESTED `{"error":{"message":...}}` body (a reverse
/// proxy or custom endpoint fronting Bedrock), an HTML page, or plain text
/// has no top-level `message` / `__type`, so it stays on the short excerpt
/// and the widened body cap can never reflect an arbitrary large or
/// nested-shaped body up to the caller via the ingress `error.message`
/// reader.
///
/// A body over [`routectl_core::MAX_ERROR_BODY_BYTES`] carries no parse and
/// is never carryable, which bounds the carried `message` too (it is a
/// substring of the body).
///
/// A genuine flat AWS error envelope carries only SCALAR top-level fields
/// (`__type` / `code` / `message` strings). Any container-valued top-level
/// field is rejected, so a wrapper such as
/// `{"message":"x","error":{"message":"<large>"}}` -- which would otherwise
/// pass the top-level-`message` check yet smuggle a large nested body into
/// the raw stored envelope -- stays on the short excerpt.
#[cfg_attr(not(feature = "bedrock"), allow(dead_code))]
pub fn is_carryable_flat_envelope(parsed: Option<&ParsedErrorBody>) -> bool {
    let Some(value) = parsed.map(ParsedErrorBody::value) else {
        return false;
    };
    let Some(obj) = value.as_object() else {
        return false;
    };
    if obj.values().any(|v| v.is_object() || v.is_array()) {
        return false;
    }
    let has_message = obj.get("message").and_then(Value::as_str).is_some();
    let (upstream_type, _) = lift_aws_error_tokens(Some(value));
    upstream_type.is_some() || has_message
}

/// [`routectl_core::redact_error_body_text`] for a body that was already
/// parsed: the redaction runs over the carried parse instead of parsing the
/// text again. A body with no parse (not JSON, over the cap, unparseable)
/// goes through the text redactor, which never parses an over-cap body.
#[cfg_attr(not(feature = "anthropic-api"), allow(dead_code))]
pub fn redacted_body_text(body: &UpstreamBody) -> Cow<'_, str> {
    let Some(parsed) = body.parsed().map(ParsedErrorBody::value) else {
        return routectl_core::redact_error_body_text(body.text());
    };
    routectl_core::redact_parsed_error_body(body.text(), parsed)
}

/// The Bedrock in-stream exception members routectl recognizes, with the
/// HTTP status AWS documents for each in the ConverseStream /
/// InvokeModelWithResponseStream response elements. Preserving the
/// documented status keeps the router's retry class and breaker debit
/// aligned with what AWS said went wrong: collapsing everything to 500
/// would turn a documented-retryable 424/408 into a generic server failure.
/// The one table both eventstream lanes and the frame layer read.
#[cfg(feature = "bedrock")]
const AWS_STREAM_EXCEPTION_STATUS: [(&str, u16); 8] = [
    ("throttlingException", 429),
    ("validationException", 400),
    ("serviceUnavailableException", 503),
    ("accessDeniedException", 403),
    ("unauthorizedException", 401),
    // "A streaming error occurred. Retry your request."
    ("modelStreamErrorException", 424),
    // "Processing time exceeded the model timeout length."
    ("modelTimeoutException", 408),
    ("internalServerException", 500),
];

/// The documented status for a recognized in-stream exception member, or
/// `None` for a name not in the table.
#[cfg(feature = "bedrock")]
pub fn aws_stream_exception_status(exception_type: &str) -> Option<u16> {
    AWS_STREAM_EXCEPTION_STATUS
        .iter()
        .find(|(name, _)| *name == exception_type)
        .map(|&(_, status)| status)
}

/// Shared 403-vs-other classification for an AWS/Bedrock upstream error.
/// Both the client-facing message ([`classify_client_error_message`]) and
/// the structured log line derive from this single source so the two
/// cannot drift. For a 403 it pre-extracts the IAM action (sanitized) and
/// whether a principal field is present; the log path surfaces both, the
/// client path surfaces only the action.
pub enum BedrockErrorClass {
    AccessDenied {
        action: Option<String>,
        // Read only by the native Bedrock lane's WARN emitter; the
        // anthropic-api mantle lift consumes `action` alone.
        #[cfg_attr(not(feature = "bedrock"), allow(dead_code))]
        principal_present: bool,
    },
    Other,
}

pub fn classify_bedrock_error(status: u16, body: &str) -> BedrockErrorClass {
    if status == 403 {
        // Sanitize the extracted action since it's a substring of an
        // upstream-controlled body. AWS error messages are machine-
        // generated today, but a compromised endpoint could embed
        // control chars; defense-in-depth.
        let action = extract_iam_action(body).map(|s| sanitize_for_log(&s));
        let principal_present = body.contains("User:") || body.contains("Principal:");
        BedrockErrorClass::AccessDenied {
            action,
            principal_present,
        }
    } else {
        BedrockErrorClass::Other
    }
}

/// What an access-denied rendering names beside the IAM action: the AWS
/// exception type (body `__type` or the `x-amzn-errortype` header) and the
/// recognized credential reason. Both are optional; the default names
/// neither.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccessDeniedDetail {
    pub aws_type: Option<String>,
    pub reason: Option<UpstreamReason>,
}

impl AccessDeniedDetail {
    /// The type segment [`access_denied_message`] renders: a bounded token,
    /// namespace-stripped, non-empty.
    fn rendered_type(&self) -> Option<&str> {
        self.aws_type
            .as_deref()
            .filter(|raw| is_bounded_aws_token(raw) && !has_account_id_run(raw))
            .map(strip_aws_namespace)
            .filter(|bare| !bare.is_empty())
    }

    /// True when a 403 carries AWS evidence: a renderable AWS type, a
    /// recognized reason, or an IAM action extracted from `body`. A 403
    /// without any of these (a proxy's HTML page) is not known to come from
    /// AWS.
    pub fn is_aws_shaped(&self, body: &str) -> bool {
        self.rendered_type().is_some()
            || self.reason.is_some()
            || extract_iam_action(body).is_some_and(|a| is_iam_action_shape(&a))
    }
}

/// Build the access-denied string shared by the client-facing message
/// ([`classify_client_error_message`]) and the DEBUG body
/// ([`sanitized_debug_body`]) so the two cannot drift on the 403 arm:
/// `bedrock access denied (<AwsType>)[: <reason>][: missing IAM action X]`.
///
/// The type segment is rendered only for a type that passes
/// [`is_bounded_aws_token`], namespace-stripped; any other type omits the
/// segment, so a type carrying an ARN or free text never reaches either
/// surface. The reason is the fixed vocabulary token, never upstream text.
///
/// The action is only surfaced if it matches the IAM `service:Action`
/// layout [`is_iam_action_shape`] accepts. A malformed upstream 403
/// could leave ARN/account text as the post-`perform:` token; an ARN
/// (`arn:aws:...` -- multiple colons, digit-only account segments,
/// slashes) fails the shape check and the segment is dropped so no
/// principal/account/resource identifier leaks via the action.
pub fn access_denied_message(detail: &AccessDeniedDetail, action: Option<String>) -> String {
    let mut message = String::from("bedrock access denied");
    if let Some(aws_type) = detail.rendered_type() {
        message.push_str(" (");
        message.push_str(aws_type);
        message.push(')');
    }
    if let Some(reason) = detail.reason {
        message.push_str(": ");
        message.push_str(reason.as_str());
    }
    if let Some(action) = action.filter(|a| is_iam_action_shape(a)) {
        message.push_str(": missing IAM action ");
        message.push_str(&action);
    }
    message
}

/// True if `s` is an IAM action in its canonical layout, and
/// [`routectl_core::scrub_upstream_text`] leaves it unchanged: a service
/// of 1-40 `[a-z0-9-]`, a single `:`, then `*` or an action of an
/// upper-case letter and up to 127 `[A-Za-z0-9]`, optionally ending in one
/// `*`, with no run of 12 or more digits (an account id). Pure char scan
/// (no regex dependency, matching `extract_iam_action`'s rationale). An
/// ARN fails because it has more than one colon and the resource segment
/// carries `/`.
pub fn is_iam_action_shape(s: &str) -> bool {
    let Some((service, action)) = s.split_once(':') else {
        return false;
    };
    is_iam_service(service)
        && is_iam_action_name(action)
        && !has_account_id_run(s)
        && matches!(routectl_core::scrub_upstream_text(s), Cow::Borrowed(_))
}

/// Longest IAM service prefix [`is_iam_action_shape`] accepts.
const MAX_IAM_SERVICE_LEN: usize = 40;

/// Longest IAM action name [`is_iam_action_shape`] accepts, before an
/// optional trailing `*`.
const MAX_IAM_ACTION_LEN: usize = 128;

/// 1 to [`MAX_IAM_SERVICE_LEN`] of `[a-z0-9-]`.
fn is_iam_service(service: &str) -> bool {
    (1..=MAX_IAM_SERVICE_LEN).contains(&service.len())
        && service
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `*`, or an upper-case letter then `[A-Za-z0-9]`, at most
/// [`MAX_IAM_ACTION_LEN`] in all, with an optional trailing `*`.
fn is_iam_action_name(action: &str) -> bool {
    if action == "*" {
        return true;
    }
    let name = action.strip_suffix('*').unwrap_or(action);
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_uppercase())
        && name.len() <= MAX_IAM_ACTION_LEN
        && bytes.all(|b| b.is_ascii_alphanumeric())
}

/// Build the body string emitted to the DEBUG `upstream error body` line.
///
/// A 403 upstream body carries the caller's principal ARN, account id, and
/// the resource ARN. None of that may reach the DEBUG log. For a 403 we
/// return an action-only string built from the shared classifier (the IAM
/// action survives as the actionable bit; ARNs and account id are dropped).
/// Every other status returns the raw body unchanged -- the shared core
/// helper sanitizes and caps it before it is logged.
pub fn sanitized_debug_body(status: u16, body: &str, detail: &AccessDeniedDetail) -> String {
    match classify_bedrock_error(status, body) {
        BedrockErrorClass::AccessDenied { action, .. } => access_denied_message(detail, action),
        BedrockErrorClass::Other => body.to_string(),
    }
}

/// Build the CLIENT-facing error message from an AWS/Bedrock upstream body.
/// Shares the 403-vs-other split with the log path via
/// [`classify_bedrock_error`] so the client path and log path cannot drift
/// on classification.
///
/// - **403** -> generic "bedrock access denied", optionally suffixed
///   with the extracted IAM action. NEVER the principal ARN, account
///   id, or resource ARN.
/// - **other** -> sanitized body excerpt capped at `MAX_LOG_BODY_EXCERPT`.
#[cfg(test)]
pub fn classify_client_error_message(
    status: u16,
    body: &str,
    detail: &AccessDeniedDetail,
) -> String {
    match classify_bedrock_error(status, body) {
        BedrockErrorClass::AccessDenied { action, .. } => access_denied_message(detail, action),
        BedrockErrorClass::Other => client_excerpt(&routectl_core::redact_error_body_text(body)),
    }
}

/// [`classify_client_error_message`] for a body that was already parsed:
/// the non-403 excerpt is redacted from the carried parse
/// ([`redacted_body_text`]) rather than a second parse of the text.
#[cfg_attr(not(feature = "anthropic-api"), allow(dead_code))]
pub fn classify_parsed_client_error_message(
    status: u16,
    body: &UpstreamBody,
    detail: &AccessDeniedDetail,
) -> String {
    match classify_bedrock_error(status, body.text()) {
        BedrockErrorClass::AccessDenied { action, .. } => access_denied_message(detail, action),
        BedrockErrorClass::Other => client_excerpt(&redacted_body_text(body)),
    }
}

fn client_excerpt(redacted: &str) -> String {
    routectl_core::sanitize_upstream_body_with_cap(redacted, routectl_core::MAX_LOG_BODY_EXCERPT)
}

/// Extract the IAM action name from an AWS error message of the form
/// `User: arn:... is not authorized to perform: bedrock-runtime:InvokeModel
/// on resource: ...`. Returns the substring between "perform: " and the
/// next whitespace. Returns None if the body doesn't match this shape
/// or the action segment is empty.
///
/// **First-match semantics**: we extract the FIRST occurrence of
/// `perform: ` in the body. AWS's error template has historically been
/// stable (the `perform: <action>` seam has held for 10+ years across
/// IAM error messages and is treated as semi-public API for IAM
/// debugging tools). If the template ever changes to embed a second
/// `perform: ` substring (e.g. inside a resource ARN), this extractor
/// would return the FIRST occurrence -- which would still be the
/// correct action for current AWS bodies but could be wrong if the
/// embedded substring appears BEFORE the canonical one. This is a
/// best-effort log field, not a contract; if the template breaks the
/// extractor returns either a stale action or `None` and the
/// surrounding 256-char `body_excerpt` log field still surfaces the
/// raw error text.
///
/// Pure string search rather than `regex` so the bedrock feature does
/// not pull regex into the binary just for this one log call.
fn extract_iam_action(body: &str) -> Option<String> {
    const NEEDLE: &str = "perform: ";
    let start = body.find(NEEDLE)? + NEEDLE.len();
    let rest = &body[start..];
    let end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
    if end == 0 {
        None
    } else {
        Some(rest[..end].to_string())
    }
}

#[cfg(test)]
#[path = "aws_error_render_tests.rs"]
mod render_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacted_body_text_is_written_anew_with_a_credential_named_key() {
        let body = r#"{"access_token":["TOKEN-SENTINEL"],"access_token":"<redacted len=7>"}"#;

        let upstream = routectl_core::UpstreamBody::new(body);

        assert_eq!(
            super::redacted_body_text(&upstream),
            r#"{"access_token":"<redacted len=7>"}"#
        );
    }

    /// The lifted token of [`classify_aws_error_type_header`], `None` for
    /// any unusable header.
    fn lifted_header_type(headers: &HeaderMap) -> Option<String> {
        match classify_aws_error_type_header(headers) {
            ErrorTypeHeaderLift::Lifted(token) => Some(token),
            _ => None,
        }
    }

    fn carryable(body: &str) -> bool {
        is_carryable_flat_envelope(UpstreamBody::new(body).parsed())
    }

    /// `strip_aws_namespace` reduces a namespaced AWS exception token to its
    /// bare name and leaves an already-bare token untouched.
    #[test]
    fn strip_aws_namespace_reduces_to_bare_token() {
        assert_eq!(
            strip_aws_namespace("com.amazonaws.bedrock#ThrottlingException"),
            "ThrottlingException"
        );
        assert_eq!(
            strip_aws_namespace("SignatureDoesNotMatch"),
            "SignatureDoesNotMatch"
        );
        // Only the final `#` splits, and an empty bare token stays empty.
        assert_eq!(strip_aws_namespace("a#b#Trailing"), "Trailing");
        assert_eq!(strip_aws_namespace("prefix#"), "");
    }

    /// `aws_exception_type_is` matches the NAMESPACED and the bare form of a
    /// discriminator identically, and refuses an unrelated exception whose
    /// name merely embeds the target (what a `contains` match would accept).
    #[test]
    fn aws_exception_type_is_matches_namespaced_and_bare_identically() {
        for raw in [
            VALIDATION_EXCEPTION_TYPE,
            "com.amazon.coral.service#ValidationException",
            "com.amazon.coral.validate#ValidationException",
        ] {
            assert!(
                aws_exception_type_is(raw, VALIDATION_EXCEPTION_TYPE),
                "`{raw}` must match the bare token"
            );
        }
        for raw in [
            "ThrottlingException",
            "com.amazon.coral.service#ThrottlingException",
            "PreValidationExceptionWrapper",
            "com.amazon.coral.service#SubValidationException",
        ] {
            assert!(
                !aws_exception_type_is(raw, VALIDATION_EXCEPTION_TYPE),
                "`{raw}` must not match the bare token"
            );
        }
    }

    /// The comparison is symmetric: all four bare/namespaced combinations of
    /// the two operands agree, so a caller holding a NAMESPACED constant gets
    /// the same verdict as one holding the bare name. A name that merely
    /// embeds the token is still rejected in every combination.
    #[test]
    fn aws_exception_type_is_normalizes_both_operands() {
        const BARE: &str = VALIDATION_EXCEPTION_TYPE;
        const NAMESPACED: &str = "com.amazon.coral.validate#ValidationException";
        for (raw, expected) in [
            (BARE, BARE),
            (BARE, NAMESPACED),
            (NAMESPACED, BARE),
            (NAMESPACED, NAMESPACED),
        ] {
            assert!(
                aws_exception_type_is(raw, expected),
                "`{raw}` vs `{expected}` must match in every bare/namespaced combination"
            );
        }

        const EMBEDDING_BARE: &str = "PreValidationExceptionWrapper";
        const EMBEDDING_NAMESPACED: &str = "com.amazon.coral.service#SubValidationException";
        for (raw, expected) in [
            (EMBEDDING_BARE, BARE),
            (EMBEDDING_BARE, NAMESPACED),
            (EMBEDDING_NAMESPACED, BARE),
            (EMBEDDING_NAMESPACED, NAMESPACED),
            (BARE, EMBEDDING_BARE),
            (NAMESPACED, EMBEDDING_NAMESPACED),
        ] {
            assert!(
                !aws_exception_type_is(raw, expected),
                "`{raw}` vs `{expected}` merely embeds the token and must not match"
            );
        }
    }

    /// A namespaced `__type` lifts to exactly the token a bare `__type`
    /// lifts to, so the provider lift and any downstream discriminator gate
    /// agree on one form.
    #[test]
    fn lift_of_namespaced_type_equals_lift_of_bare_type() {
        let namespaced = serde_json::from_str::<Value>(
            r#"{"__type":"com.amazon.coral.service#ThrottlingException"}"#,
        )
        .ok();
        let bare = serde_json::from_str::<Value>(r#"{"__type":"ThrottlingException"}"#).ok();
        assert_eq!(
            lift_aws_error_tokens(namespaced.as_ref()),
            lift_aws_error_tokens(bare.as_ref())
        );
    }

    /// The header lift reduces a namespaced discriminator to the same token a
    /// bare one yields, across both the plain and the coral-URL-tailed form.
    #[test]
    fn header_lift_of_namespaced_type_equals_lift_of_bare_type() {
        let bare = lifted_header_type(&headers_with_error_type(&[VALIDATION_EXCEPTION_TYPE]));
        assert_eq!(bare.as_deref(), Some(VALIDATION_EXCEPTION_TYPE));
        for raw in [
            "com.amazon.coral.service#ValidationException",
            "com.amazon.coral.service#ValidationException:http://internal.example/coral/",
        ] {
            assert_eq!(
                lifted_header_type(&headers_with_error_type(&[raw])),
                bare,
                "header `{raw}` must lift to the bare token"
            );
        }
    }

    /// The AWS envelope lift reads `__type` (namespace-stripped) and a
    /// top-level `code`, and is inert on native-shaped or tokenless JSON.
    #[test]
    fn lift_aws_error_tokens_lifts_type_and_code() {
        let namespaced = serde_json::from_str::<Value>(
            r#"{"__type":"com.amazonaws.bedrock#ThrottlingException"}"#,
        )
        .ok();
        assert_eq!(
            lift_aws_error_tokens(namespaced.as_ref()),
            (Some("ThrottlingException".to_string()), None)
        );

        let with_code = serde_json::from_str::<Value>(r#"{"code":"SignatureDoesNotMatch"}"#).ok();
        assert_eq!(
            lift_aws_error_tokens(with_code.as_ref()),
            (None, Some("SignatureDoesNotMatch".to_string()))
        );

        // A JSON body carrying neither token yields no lift.
        let tokenless = serde_json::from_str::<Value>(r#"{"ok":true}"#).ok();
        assert_eq!(lift_aws_error_tokens(tokenless.as_ref()), (None, None));
        // A non-JSON body yields no lift.
        assert_eq!(lift_aws_error_tokens(None), (None, None));
    }

    /// The lift reads TOP-LEVEL keys, so a native nested `{"error": {...}}`
    /// envelope (Anthropic or OpenAI shape) never triggers it -- the
    /// first-party classifier always wins.
    #[test]
    fn lift_aws_error_tokens_is_inert_on_native_nested_shape() {
        let native = serde_json::from_str::<Value>(
            r#"{"error":{"type":"rate_limit_exceeded","code":"slow_down"}}"#,
        )
        .ok();
        assert_eq!(lift_aws_error_tokens(native.as_ref()), (None, None));
    }

    /// An ARN/principal-bearing `__type` (spaces, slashes, colons from a
    /// malicious or buggy upstream) fails the token bound and lifts as
    /// `None`, so it can never smuggle principal material into a
    /// client-facing `error.type` past the 403 scrub.
    #[test]
    fn lift_drops_arn_bearing_type_token() {
        let arn_type = serde_json::from_str::<Value>(
            r#"{"__type":"User: arn:aws:iam::123456789012:role/x is not authorized"}"#,
        )
        .ok();
        assert_eq!(lift_aws_error_tokens(arn_type.as_ref()), (None, None));
    }

    /// A code carrying ARN/account text (slashes) is dropped while a normal
    /// namespaced type on the same body still lifts stripped -- the bound is
    /// per-token, not all-or-nothing.
    #[test]
    fn lift_drops_arn_bearing_code_but_keeps_clean_type() {
        let mixed = serde_json::from_str::<Value>(
            r#"{"__type":"com.amazonaws.bedrock#ValidationException","code":"arn:aws:iam::123456789012:role/x"}"#,
        )
        .ok();
        assert_eq!(
            lift_aws_error_tokens(mixed.as_ref()),
            (Some("ValidationException".to_string()), None)
        );
    }

    /// A token past the length cap lifts as `None` -- an oversized blob never
    /// reaches a client-facing error field even if its charset is clean.
    #[test]
    fn lift_drops_oversized_token() {
        let oversized = "a".repeat(MAX_AWS_TOKEN_LEN + 1);
        let body = serde_json::from_str::<Value>(&format!(r#"{{"code":"{oversized}"}}"#)).ok();
        assert_eq!(lift_aws_error_tokens(body.as_ref()), (None, None));
    }

    #[test]
    fn extract_iam_action_pulls_action_from_aws_403_body() {
        // Real-world AWS error body shape. The `perform: ` substring
        // is the stable seam.
        let body = "User: arn:aws:iam::123456789012:user/foo is not authorized to \
                    perform: bedrock-runtime:InvokeModelWithResponseStream on resource: \
                    arn:aws:bedrock:us-east-1::foundation-model/anthropic.claude-haiku-4-5";
        assert_eq!(
            extract_iam_action(body),
            Some("bedrock-runtime:InvokeModelWithResponseStream".to_string())
        );
    }

    #[test]
    fn extract_iam_action_returns_none_for_unrelated_body() {
        assert_eq!(extract_iam_action(""), None);
        assert_eq!(extract_iam_action("Some other validation error"), None);
        // Edge case: "perform: " followed by EOF or whitespace -> None.
        assert_eq!(extract_iam_action("perform: "), None);
    }

    #[test]
    fn extract_iam_action_first_match_when_pattern_appears_twice() {
        // First-match semantics: if the AWS template ever embeds a
        // second `perform: ` (e.g. in a resource ARN), we return the
        // FIRST occurrence. Pin this so the contract is explicit.
        let body = "perform: bedrock:InvokeModel on resource: \
                    arn:aws:fake:perform: bedrock:OtherAction";
        assert_eq!(
            extract_iam_action(body),
            Some("bedrock:InvokeModel".to_string())
        );
    }

    #[test]
    fn sanitized_debug_body_403_drops_arn_and_account_keeps_action() {
        // A real 403 body carries principal ARN + account id + resource
        // ARN. The DEBUG body must surface only the IAM action.
        let body = "User: arn:aws:iam::123456789012:user/foo is not authorized to \
                    perform: bedrock-runtime:InvokeModelWithResponseStream on resource: \
                    arn:aws:bedrock:us-east-1::foundation-model/anthropic.claude-haiku-4-5";
        let got = sanitized_debug_body(403, body, &AccessDeniedDetail::default());
        assert!(
            !got.contains("arn:aws:"),
            "403 debug body must not contain any ARN, got: {got}"
        );
        assert!(
            !got.contains("123456789012"),
            "403 debug body must not contain the account id, got: {got}"
        );
        assert!(
            got.contains("bedrock-runtime:InvokeModelWithResponseStream"),
            "403 debug body must keep the IAM action, got: {got}"
        );
    }

    #[test]
    fn sanitized_debug_body_non_403_passes_body_through() {
        // Non-403 statuses keep the current behavior: the raw body is
        // returned (the shared core helper sanitizes + caps it on log).
        let body = "validation error: malformed request";
        assert_eq!(
            sanitized_debug_body(400, body, &AccessDeniedDetail::default()),
            body
        );
        assert_eq!(
            sanitized_debug_body(500, body, &AccessDeniedDetail::default()),
            body
        );
    }

    #[test]
    fn sanitized_debug_body_403_malformed_action_falls_back_to_generic() {
        // A malformed 403 body whose post-`perform:` token is an ARN /
        // account fragment (not a `service:Action` shape) must NOT leak
        // that token into the DEBUG body via the supposedly-safe action
        // string. The shape check rejects it and falls back to the
        // generic message.
        let body = "User: x is not authorized to perform: \
                    arn:aws:iam::123456789012:role/x on resource: y";
        let got = sanitized_debug_body(403, body, &AccessDeniedDetail::default());
        assert!(
            !got.contains("arn:aws:"),
            "malformed-action 403 debug body must not contain any ARN, got: {got}"
        );
        assert!(
            !got.contains("123456789012"),
            "malformed-action 403 debug body must not contain the account id, got: {got}"
        );
        assert_eq!(
            got, "bedrock access denied",
            "malformed action must fall back to the generic message, got: {got}"
        );
    }

    #[test]
    fn is_iam_action_shape_accepts_the_canonical_service_action_layout() {
        for action in [
            "bedrock:InvokeModel",
            "bedrock-runtime:InvokeModelWithResponseStream",
            "bedrock-mantle:CreateInference",
            "execute-api:Invoke",
            "ec2:AssignIpv6Addresses",
            "s3:Get*",
            "bedrock:*",
        ] {
            assert!(is_iam_action_shape(action), "{action}");
        }
    }

    #[test]
    fn is_iam_action_shape_refuses_any_other_layout() {
        let github_pat = format!("{}_{}", ["git", "hub"].concat(), "pat_Q1w2E3r4T5y6U7i8O9p0");
        let stripe_key = format!("{}_{}", ["s", "k"].concat(), "live_Q1w2E3r4T5y6U7i8O9p0");
        let lower_first_action = format!("bedrock:q1w2E3r4T5{}", "Q1w2E3r4T5".repeat(3));
        let digit_first_action = format!("bedrock:71w2E3r4T5{}", "Q1w2E3r4T5".repeat(3));
        let rows = [
            (
                "token prefix as the service",
                format!("{github_pat}:Invoke"),
            ),
            ("vendor key as the service", format!("{stripe_key}:Foo")),
            ("lower-case-first 40-char action", lower_first_action),
            ("digit-first 40-char action", digit_first_action),
            ("upper-case service", "Bedrock:InvokeModel".to_owned()),
            ("dotted service", "bedrock.runtime:InvokeModel".to_owned()),
            (
                "service one past the bound",
                format!("{}:Invoke", "b".repeat(MAX_IAM_SERVICE_LEN + 1)),
            ),
            (
                "action one past the bound",
                format!("bedrock:I{}", "n".repeat(MAX_IAM_ACTION_LEN)),
            ),
            ("star inside the action", "s3:Get*Object".to_owned()),
            ("two trailing stars", "s3:Get**".to_owned()),
            ("arn", "arn:aws:iam::123456789012:role/x".to_owned()),
            ("no colon", "noColon".to_owned()),
            ("empty service", ":InvokeModel".to_owned()),
            ("empty action", "bedrock:".to_owned()),
            ("slash in the action", "svc:Action/with/slash".to_owned()),
            ("non-ascii action", "bedrock:Invoke\u{e9}".to_owned()),
            ("empty", String::new()),
        ];
        let accepted: Vec<&str> = rows
            .iter()
            .filter(|(_, action)| is_iam_action_shape(action))
            .map(|(name, _)| *name)
            .collect();
        assert!(accepted.is_empty(), "accepted: {accepted:?}");
        assert!(
            is_iam_action_shape(&format!("bedrock:I{}", "n".repeat(MAX_IAM_ACTION_LEN - 1))),
            "an action at the bound stays"
        );
        assert!(
            is_iam_action_shape(&format!("{}:Invoke", "b".repeat(MAX_IAM_SERVICE_LEN))),
            "a service at the bound stays"
        );
    }

    #[test]
    fn is_iam_action_shape_rejects_an_account_id_run_in_either_segment() {
        let rows = [
            ("action segment", "s3:A123456789012"),
            ("service segment", "123456789012:InvokeModel"),
            ("run inside the action", "bedrock:Invoke123456789012Model"),
        ];
        for (name, token) in rows {
            assert!(!is_iam_action_shape(token), "{name}: {token}");
        }
        assert!(is_iam_action_shape("bedrock:InvokeModel"));
        assert!(
            is_iam_action_shape("svc:Action12345678901"),
            "11 digits stay"
        );
    }

    #[test]
    fn client_403_message_carries_action_not_principal_arn() {
        // A real AWS 403 body names the principal ARN, account id, and
        // resource ARN. The client-facing message must surface ONLY the
        // IAM action -- never the principal/account/resource identifiers.
        let body = "User: arn:aws:iam::123456789012:role/AppRole is not \
                    authorized to perform: bedrock-runtime:InvokeModel on \
                    resource: arn:aws:bedrock:us-east-1::foundation-model/\
                    anthropic.claude-haiku-4-5";
        let msg = classify_client_error_message(403, body, &AccessDeniedDetail::default());
        assert!(
            msg.contains("bedrock-runtime:InvokeModel"),
            "client message should carry the IAM action: {msg}"
        );
        assert!(
            !msg.contains("arn:aws:iam"),
            "client message leaked the principal ARN: {msg}"
        );
        assert!(
            !msg.contains("123456789012"),
            "client message leaked the account id: {msg}"
        );
        assert!(
            !msg.contains("foundation-model"),
            "client message leaked the resource ARN: {msg}"
        );
    }

    #[test]
    fn client_403_without_action_is_generic_no_arn_leak() {
        // A 403 body that doesn't match the `perform: ` template yields
        // a generic message with NO body leak.
        let body = "User: arn:aws:iam::123456789012:role/AppRole denied for \
                    some other reason";
        let msg = classify_client_error_message(403, body, &AccessDeniedDetail::default());
        assert!(
            !msg.contains("arn:aws:iam"),
            "generic 403 message leaked the principal ARN: {msg}"
        );
        assert!(
            !msg.contains("123456789012"),
            "generic 403 message leaked the account id: {msg}"
        );
        assert_eq!(msg, "bedrock access denied");
    }

    #[test]
    fn client_non_403_message_capped_at_max_excerpt() {
        // A non-403 oversized body is sanitized and capped so an
        // unbounded raw body never reaches the client. The cap helper
        // keeps at most MAX_LOG_BODY_EXCERPT body chars plus a short
        // fixed truncation marker -- bounded regardless of input size.
        const MARKER_LEN: usize = "... [truncated]".len();
        let oversized = routectl_core::MAX_LOG_BODY_EXCERPT * 4;
        let body = "x".repeat(oversized);
        let msg = classify_client_error_message(400, &body, &AccessDeniedDetail::default());
        assert!(
            msg.len() <= routectl_core::MAX_LOG_BODY_EXCERPT + MARKER_LEN,
            "non-403 client message exceeded the bounded excerpt: {} > {}",
            msg.len(),
            routectl_core::MAX_LOG_BODY_EXCERPT + MARKER_LEN
        );
        assert!(
            msg.len() < oversized,
            "non-403 client message was not truncated: {} (input {})",
            msg.len(),
            oversized
        );
    }

    /// A flat AWS envelope with a top-level `__type` and/or `message`, within
    /// the byte ceiling, is carryable -- the shape the capability matcher
    /// re-parses.
    #[test]
    fn carryable_accepts_flat_aws_envelope() {
        let with_both =
            r#"{"__type":"com.amazon.coral.validate#ValidationException","message":"bad field"}"#;
        assert!(carryable(with_both));
        // Top-level message alone (no __type) still counts as the flat shape.
        let message_only = r#"{"message":"bad field"}"#;
        assert!(carryable(message_only));
        // __type alone (a tokenless throttle-style body) still counts.
        let type_only = r#"{"__type":"com.amazonaws.bedrock#ThrottlingException"}"#;
        assert!(carryable(type_only));
    }

    /// A NESTED `{"error":{"message":...}}` envelope (proxy / custom endpoint),
    /// an HTML page, plain text, and a non-object body are all NOT carryable:
    /// they have no top-level `message` / `__type`, so they keep the short
    /// excerpt and cannot reflect a large body to the caller.
    #[test]
    fn carryable_rejects_non_flat_shapes() {
        let nested = r#"{"error":{"message":"leaked detail"}}"#;
        assert!(!carryable(nested));
        let html = "<!DOCTYPE html><html>error</html>";
        assert!(!carryable(html));
        let plain = "gateway timeout";
        assert!(!carryable(plain));
        let array = r#"["message","__type"]"#;
        assert!(!carryable(array));
    }

    /// A wrapper carrying a top-level string `message` AND a container-valued
    /// field (a nested `error` object smuggling a large body) is NOT
    /// carryable: only genuinely flat scalar-field envelopes pass, so the
    /// top-level-`message` check cannot be tricked into storing a large
    /// nested body raw.
    #[test]
    fn carryable_rejects_wrapper_with_container_field() {
        let wrapper = r#"{"message":"x","error":{"message":"large nested body"}}"#;
        assert!(!carryable(wrapper));
        // A flat envelope whose `message` is itself an OBJECT (not a string)
        // is likewise rejected.
        let object_message = r#"{"__type":"ValidationException","message":{"detail":"x"}}"#;
        assert!(!carryable(object_message));
    }

    /// A flat envelope whose whole body runs past the byte ceiling is NOT
    /// carryable: the ceiling bounds both the routing-path parse and the
    /// carried message (a substring of the body).
    #[test]
    fn carryable_rejects_over_ceiling_body() {
        let oversized = "x".repeat(routectl_core::MAX_ERROR_BODY_BYTES);
        let body = format!(r#"{{"__type":"ValidationException","message":"{oversized}"}}"#);
        assert!(body.len() > routectl_core::MAX_ERROR_BODY_BYTES);
        assert!(!carryable(&body));
    }

    use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

    const ERROR_TYPE_HEADER_NAME: &str = "x-amzn-errortype";

    /// The shape bedrock-runtime serves on a 400: the bare exception name
    /// followed by `:` and a vendor URL tail. The URL tail must never survive
    /// the lift.
    const ERROR_TYPE_VALUE: &str = "ValidationException:http://example.invalid/errtype/";

    fn headers_with_error_type(values: &[&str]) -> HeaderMap {
        let name = HeaderName::from_static(ERROR_TYPE_HEADER_NAME);
        let mut headers = HeaderMap::new();
        for v in values {
            headers.append(name.clone(), HeaderValue::from_str(v).unwrap());
        }
        headers
    }

    /// A header value of the served shape lifts to the bare,
    /// namespace-stripped exception name -- the URL tail past the first `:`
    /// is dropped.
    #[test]
    fn header_lift_strips_url_tail() {
        let headers = headers_with_error_type(&[ERROR_TYPE_VALUE]);
        assert_eq!(
            lifted_header_type(&headers),
            Some("ValidationException".to_string())
        );
    }

    /// A bare exception name with no `:` tail lifts unchanged, and a value
    /// whose head is namespaced (`...#Name:url`) lifts the stripped name.
    #[test]
    fn header_lift_handles_bare_and_namespaced_heads() {
        let bare = headers_with_error_type(&["ThrottlingException"]);
        assert_eq!(
            lifted_header_type(&bare),
            Some("ThrottlingException".to_string())
        );
        let namespaced = headers_with_error_type(&[
            "com.amazon.coral.validate#ValidationException:http://internal.example/coral/",
        ]);
        assert_eq!(
            lifted_header_type(&namespaced),
            Some("ValidationException".to_string())
        );
    }

    /// Repeated identical entries are ambiguous, and differing entries
    /// conflict -- both fail closed with distinct reason labels so a
    /// duplicated or proxy-merged header can never seed a false classifier.
    #[test]
    fn header_lift_fails_closed_on_duplicate_and_conflicting_values() {
        let duplicate = headers_with_error_type(&[ERROR_TYPE_VALUE, ERROR_TYPE_VALUE]);
        assert_eq!(lifted_header_type(&duplicate), None);
        assert_eq!(
            classify_aws_error_type_header(&duplicate).unusable_reason(),
            Some("ambiguous")
        );
        let conflicting =
            headers_with_error_type(&["ValidationException:x", "ThrottlingException:y"]);
        assert_eq!(lifted_header_type(&conflicting), None);
        assert_eq!(
            classify_aws_error_type_header(&conflicting).unusable_reason(),
            Some("conflict")
        );
    }

    /// A non-UTF8 value, an empty value, and a URL-tail-only value (a leading
    /// `:` leaving an empty head) all lift as `None` with the `invalid`
    /// reason. An absent header is `missing`.
    #[test]
    fn header_lift_fails_closed_on_malformed_and_missing() {
        let name = HeaderName::from_static(ERROR_TYPE_HEADER_NAME);
        let mut non_utf8 = HeaderMap::new();
        non_utf8.append(
            name.clone(),
            HeaderValue::from_bytes(&[0xff, 0xfe]).unwrap(),
        );
        assert_eq!(lifted_header_type(&non_utf8), None);
        assert_eq!(
            classify_aws_error_type_header(&non_utf8).unusable_reason(),
            Some("invalid")
        );

        let empty = headers_with_error_type(&[""]);
        assert_eq!(lifted_header_type(&empty), None);
        assert_eq!(
            classify_aws_error_type_header(&empty).unusable_reason(),
            Some("invalid")
        );

        let url_tail_only = headers_with_error_type(&[":http://example.invalid/errtype/"]);
        assert_eq!(lifted_header_type(&url_tail_only), None);
        assert_eq!(
            classify_aws_error_type_header(&url_tail_only).unusable_reason(),
            Some("invalid")
        );

        let absent = HeaderMap::new();
        assert_eq!(lifted_header_type(&absent), None);
        assert_eq!(
            classify_aws_error_type_header(&absent).unusable_reason(),
            Some("missing")
        );
    }

    /// Each fixed reason label owns a distinct bounded counter slot: bumping
    /// one advances only that slot. An unknown label is a no-op that reads
    /// back 0. In a process of its own, since other tests raise the counters.
    #[test]
    fn unusable_header_counter_bumps_each_reason_slot() {
        routectl_testkit::child_process::in_child(
            module_path!(),
            "unusable_header_counter_bumps_each_reason_slot",
            &[],
            |_| {
                let reasons = ["missing", "invalid", "ambiguous", "conflict"];
                let counts = || reasons.map(error_type_header_unusable_count);
                for (slot, reason) in reasons.into_iter().enumerate() {
                    let mut expected = counts();
                    expected[slot] += 1;
                    incr_error_type_header_unusable(reason);
                    assert_eq!(counts(), expected, "{reason} advances its own slot by one");
                }
                // An out-of-set label never allocates a slot and reads back 0.
                let before = counts();
                incr_error_type_header_unusable("bogus");
                assert_eq!(counts(), before, "an unknown label moves no slot");
                assert_eq!(error_type_header_unusable_count("bogus"), 0);
            },
        );
    }
}
