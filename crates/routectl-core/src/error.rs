//! The crate-wide [`enum@Error`] type and its [`Result`] alias.
//!
//! One error enum spans caller errors, configuration failures,
//! upstream/provider failures, and unexpected runtime faults. The HTTP
//! boundary maps each variant to a status and a client-safe body while
//! keeping operator detail in logs.

use std::fmt;

use thiserror::Error;

use crate::{
    EligibilityReason, ParsedErrorBody, RefusalReason, ReplyDefect, ReplyFault, ScopeRow,
    StreamFailureKind, UpstreamBody, UpstreamReason, scrub_upstream_text, scrub_upstream_value,
};

/// What a client-facing message ends with when `routectl doctor` shows the
/// cause the message itself leaves out.
pub const DOCTOR_HINT: &str = "run `routectl doctor` to see why";

/// Convenience alias defaulting the error type to [`enum@Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

// `Error` is returned pervasively as `Result<_, Error>`, so its size is the
// success slot's size too. The two upstream classifier strings are
// `Box<str>` (16 bytes) rather than `String` (24), and the request id,
// parsed body, typed reason, scope row and client detail share one boxed
// `UpstreamExtras`, to keep the enum below clippy's `result_large_err` threshold (it fires AT 128 bytes) without a
// lint suppression.
const _: () = assert!(std::mem::size_of::<Error>() <= 128);

/// The crate-wide error type spanning caller errors, configuration
/// failures, upstream/provider failures, and unexpected runtime faults.
/// The HTTP boundary maps each variant to a status and a client-safe
/// body; operator detail stays in logs.
///
/// Upstream-authored text (the [`Error::Upstream`] body and the free text
/// of [`Error::Streaming`], [`Error::Auth`], [`Error::StoredLogin`] and
/// [`Error::NormalizeResponse`]) renders through
/// [`crate::scrub_upstream_text`] in both Display and Debug; the carried
/// fields stay raw for the classifiers that read them. An `Upstream` body
/// that already ends in `... [truncated]` (a lane's carried excerpt) is
/// scrubbed through the marker's dots with its ` [truncated]` set aside, and
/// ends in exactly one marker.
///
/// `Debug` is hand-written (not derived) so the [`Error::Upstream`] `body`
/// -- which can now carry a request-fault envelope up to
/// [`crate::MAX_ERROR_BODY_BYTES`] -- renders as a bounded excerpt with a
/// length marker rather than in full. Every `?e` log sink across all lanes
/// is bounded from one place; see the [`fmt::Debug`] impl below.
#[derive(Error)]
pub enum Error {
    /// An upstream provider returned an HTTP error. Carries the operator
    /// detail plus structured classifiers (`retry_after`, `upstream_type`,
    /// `upstream_code`) consumed by the router and surfaced to callers.
    #[error(
        "provider `{provider}`: upstream HTTP {status}: {}",
        crate::log_safe::scrub_marked_excerpt(.body)
    )]
    Upstream {
        /// Provider that produced the error.
        provider: String,
        /// Upstream HTTP status code.
        status: u16,
        /// Operator-facing detail from the upstream response, carried raw;
        /// the Display and Debug renderings scrub it.
        body: String,
        /// Optional reset hint parsed from the upstream response (e.g.
        /// a `Retry-After` header). Consumed structurally by the router
        /// and circuit breaker to park the provider for the indicated
        /// duration; intentionally NOT surfaced in the Display string.
        /// `None` when the upstream sent no hint or it was unparseable.
        retry_after: Option<std::time::Duration>,
        /// The upstream error classifier (`error.type` on the OpenAI /
        /// Anthropic error envelope), e.g. `rate_limit_exceeded`,
        /// `context_length_exceeded`, `permission_error`. Captured by
        /// the provider error readers and surfaced by the ingress so an
        /// SDK that branches on `error.type` keeps the upstream signal
        /// instead of a generic collapse. `None` when the upstream sent
        /// no parseable type. NOT surfaced in the Display string.
        upstream_type: Option<Box<str>>,
        /// The upstream error code (`error.code` on the OpenAI error
        /// envelope; numeric codes are stringified). `None` when absent.
        /// NOT surfaced in the Display string.
        upstream_code: Option<Box<str>>,
        /// The upstream correlation id, the parsed body, the typed
        /// [`UpstreamReason`], the recognized [`ScopeRow`] and the client
        /// detail; read them through [`Error::upstream_request_id`],
        /// [`Error::parsed_body`], [`Error::upstream_reason`],
        /// [`Error::scope_row`] and [`Error::client_detail`]. NOT surfaced
        /// in the Display string.
        extras: UpstreamExtras,
    },

    /// Request could not be normalized into the canonical shape for the
    /// named provider. The [`RefusalReason`] names the structural reason;
    /// it is NOT surfaced in the Display string.
    #[error("provider `{0}`: request normalization failed: {1}")]
    NormalizeRequest(String, String, RefusalReason),

    /// Upstream response could not be normalized back to canonical shape
    /// for the named provider, or its bytes stopped before its end
    /// ([`ReplyFault::cut`]). Its Debug shows the carried
    /// [`Error::reply_defect`] in place of the text.
    #[error(
        "provider `{}`: response normalization failed: {}",
        .0,
        scrub_upstream_text(.1)
    )]
    NormalizeResponse(String, ReplyFault),

    /// The named provider is not configured.
    #[error("provider `{0}` not configured")]
    UnknownProvider(String),

    /// The named alias is not configured.
    #[error("alias `{0}` not configured")]
    UnknownAlias(String),

    /// The named model is configured, but its provider could not be built.
    /// Holds the requested name only, never the entry or the reason.
    #[error(
        "model `{}` is configured but failed to load; {}",
        crate::sanitize_for_log(.0),
        DOCTOR_HINT
    )]
    ModelNotLoaded(String),

    /// Authentication failed or credentials were missing.
    #[error("auth: {}", scrub_upstream_text(.0))]
    Auth(String),

    /// A stored login could not be used: it is missing, cannot be read, or
    /// could not be renewed. Displays and classifies like [`Error::Auth`],
    /// which carries every credential failure that is not a stored login. It
    /// may pass, so a request goes on to its next target after it, a token
    /// count and a login the upstream has just rejected included.
    #[error("auth: {}", scrub_upstream_text(.0))]
    StoredLogin(String),

    /// A credential is known to be unusable with exact evidence of why, and
    /// no upstream error is left to carry the reason: a terminal OAuth
    /// refresh, or every reachable seat already parked on a credential
    /// rejection. Displays like [`Error::Auth`] and classifies the same; read
    /// the reason through [`Error::upstream_reason`].
    #[error("auth: {detail}")]
    Credential {
        /// Operator detail; never surfaced to a client.
        detail: String,
        /// Why the credential is unusable.
        reason: UpstreamReason,
        /// Epoch-ms deadline of the earliest seat park when every reachable
        /// seat was parked; `None` for a terminal refresh failure, which
        /// parks nothing until the seat's next attempt settles it.
        parked_until_ms: Option<u64>,
    },

    /// A configuration value failed validation: malformed TOML, a
    /// missing required field, an invalid alias/model/provider entry,
    /// or a startup policy check (e.g. refusing a public bind without
    /// listener tokens). Detected when parsing or building from
    /// config, NOT during request processing. Surfaces as HTTP 500
    /// `config_error` with the detail suppressed from the client body
    /// (operators read the full message in logs). For unexpected
    /// runtime failures (serialization bugs, IO, impossible states)
    /// use `Internal` instead -- a client seeing `config_error` for a
    /// serialization bug is misleading and unactionable.
    #[error("config: {0}")]
    Config(String),

    /// An unexpected runtime failure that is neither caller error nor
    /// an upstream/provider problem: a response/chunk serialization
    /// bug, a socket bind / serve-loop / local_addr IO failure, or an
    /// "impossible state" path that no better variant covers. Surfaces
    /// as HTTP 500 `internal_error` with a generic client body -- the
    /// detail is for operators (logs), never exposed to callers.
    /// Distinct from `Config` (configuration validation) and `Io`
    /// (a bare `std::io::Error` carried verbatim via `#[from]`).
    #[error("internal: {0}")]
    Internal(String),

    /// Request rejected because a body failed a static invariant.
    /// Produced both by ingress adapters (e.g. cache_control
    /// 4-breakpoint cap, TTL ordering) and by egress translation in
    /// `routectl-providers` (e.g. a tool_use block the openai-compat
    /// lift cannot carry). HTTP handlers surface this as 400 Bad
    /// Request. The [`RefusalReason`] is operator vocabulary and never
    /// reaches the client text.
    #[error("validation: {0}")]
    Validation(String, RefusalReason),

    /// A provider refused to send a request because this egress has no legal
    /// representation for it, decided locally before any network I/O.
    ///
    /// Routes as a bad request for the fallback decision, and nothing else: it
    /// carries no upstream status, so no per-provider status remap can
    /// reclassify it, and the router never retries it on the same seat, never
    /// debits the seat's health for it, and never learns a capability from it.
    /// The next target in the chain builds from the untouched canonical
    /// request. `detail` names the shape only and never carries request
    /// content. Surfaces as HTTP 400 `invalid_request_error`.
    #[error("provider `{provider}`: refused before egress: {detail}")]
    LocalRefusal {
        /// Provider that refused the request.
        provider: String,
        /// Why the request has no legal representation on this egress.
        detail: String,
        /// The typed reason for the refusal; never part of the client text.
        reason: RefusalReason,
    },

    /// A streaming (SSE) transport or framing failure. The text can reach the
    /// client and may quote the reply; Debug shows the carried
    /// [`Error::reply_defect`] in its place.
    #[error("streaming: {}", scrub_upstream_text(.0))]
    Streaming(ReplyFault),

    /// The provider does not implement an optional `Provider` trait
    /// method (e.g. `count_tokens`). Producers: the default trait
    /// impl on `Provider` for any provider that hasn't overridden the
    /// method. Surfaces as 501 Not Implemented at the HTTP boundary
    /// and is NEVER retried (the next retry would land on the same
    /// provider with the same default impl). Distinct from `Validation`
    /// (caller error) and `Upstream` (request reached a provider but
    /// the upstream rejected it) -- this signals "routectl can't run
    /// this operation against this provider at all".
    #[error("not implemented for provider `{0}`: {1}")]
    NotImplemented(String, String),

    /// No lane in the request's chain can give the request a capability it
    /// needs, so routectl refuses before any upstream contact: each lane holds
    /// a confirmed negative for it, or cannot be sent it (a required web
    /// search on a lane whose format has no search tool). Surfaces as HTTP
    /// 400 `invalid_request_error` naming only the capability key; the lanes
    /// are operator detail (logs and the usage row) and stay out of both the
    /// client body and the Display string.
    /// Build it with [`Error::capability_unsupported_everywhere`].
    #[error("capability `{capability}` is unsupported on every lane")]
    CapabilityUnsupportedEverywhere {
        /// The canonical capability key the request needs.
        capability: Box<str>,
        /// The learned lane keys that refuse the capability or cannot be sent
        /// it.
        lanes: Box<[Box<str>]>,
    },

    /// routectl declined to send the request because no target in its chain
    /// was eligible, decided locally before any upstream contact. Surfaces as
    /// HTTP 503 whose error type is the reason token, with a `Retry-After`
    /// header when the earliest recovery is known. The Display string names
    /// only the token.
    #[error("locally unavailable: {}", reason.as_str())]
    LocallyUnavailable {
        /// Why the request was refused.
        reason: EligibilityReason,
        /// Earliest known recovery; `None` when it is unknown.
        retry_after: Option<std::time::Duration>,
        /// Whether `reason` is about a stored login. `false` for any other
        /// credential and for a reason that is not about a credential.
        stored_login: bool,
    },

    /// A bare `std::io::Error` carried verbatim.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),

    /// A request body that does not parse as JSON. Built explicitly at an
    /// ingress parse; a failure to serialize a value routectl built is a
    /// routectl bug and is an [`Error::Internal`] instead.
    #[error("json: {0}")]
    Json(serde_json::Error),
}

/// Hand-written `Debug` for [`enum@Error`]. Identical to the derived form
/// for every variant and every field EXCEPT [`Error::LocalRefusal`]'s
/// `detail`, which renders through [`crate::sanitize_detail_for_log`], the
/// upstream-authored text of [`Error::Streaming`], [`Error::Auth`],
/// [`Error::StoredLogin`] and [`Error::NormalizeResponse`], which renders
/// through [`crate::scrub_upstream_text`] (as their Display does) or, where
/// the error carries a [`ReplyDefect`], as that defect instead, and
/// [`Error::Upstream`]'s `body`:
/// that renders as a `body_excerpt` (capped at [`crate::MAX_LOG_BODY_EXCERPT`]
/// chars) plus a `body_len` total-byte marker, so a request-fault envelope
/// carried up to [`crate::MAX_ERROR_BODY_BYTES`] cannot flood a `?e` log
/// sink (retry / fallback / stream-fallback WARN lines) at full size. Only
/// the Debug rendering is bounded; the classifiers and the capability
/// matcher read the carried parse ([`Error::parsed_body`]), never this
/// rendering. From `extras` it
/// renders the request id and the typed reason (as its stable token), never
/// the parsed body, and the [`Error::reply_defect`] where it carries one. A
/// carried [`RefusalReason`] also renders as its stable
/// token.
impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Upstream {
                provider,
                status,
                body,
                retry_after,
                upstream_type,
                upstream_code,
                extras,
            } => {
                let mut out = f.debug_struct("Upstream");
                out.field("provider", provider)
                    .field("status", status)
                    .field(
                        "body_excerpt",
                        &body_debug_excerpt(body, extras.own_bytes(body)),
                    )
                    .field("body_len", &body.len())
                    .field("retry_after", retry_after)
                    .field(
                        "upstream_type",
                        &upstream_type.as_deref().map(crate::upstream_label_for_log),
                    )
                    .field(
                        "upstream_code",
                        &upstream_code.as_deref().map(crate::upstream_label_for_log),
                    )
                    .field("upstream_request_id", &extras.request_id_for_log())
                    .field(
                        "upstream_reason",
                        &extras.reason().map(UpstreamReason::as_str),
                    )
                    .field("scope_row", &extras.scope_row().map(ScopeRow::as_str));
                if let Some(defect) = self.reply_defect() {
                    out.field("reply_defect", &format_args!("{defect}"));
                }
                out.finish()
            }
            Self::NormalizeRequest(a, b, reason) => f
                .debug_tuple("NormalizeRequest")
                .field(a)
                .field(b)
                .field(&reason.as_str())
                .finish(),
            Self::NormalizeResponse(a, b) => f
                .debug_tuple("NormalizeResponse")
                .field(a)
                .field(b)
                .finish(),
            Self::UnknownProvider(s) => f.debug_tuple("UnknownProvider").field(s).finish(),
            Self::UnknownAlias(s) => f.debug_tuple("UnknownAlias").field(s).finish(),
            Self::ModelNotLoaded(s) => f
                .debug_tuple("ModelNotLoaded")
                .field(&crate::sanitize_for_log(s))
                .finish(),
            Self::Auth(s) => f
                .debug_tuple("Auth")
                .field(&scrub_upstream_text(s))
                .finish(),
            Self::StoredLogin(s) => f
                .debug_tuple("StoredLogin")
                .field(&scrub_upstream_text(s))
                .finish(),
            Self::Credential {
                detail,
                reason,
                parked_until_ms,
            } => f
                .debug_struct("Credential")
                .field("detail", detail)
                .field("reason", &reason.as_str())
                .field("parked_until_ms", parked_until_ms)
                .finish(),
            Self::Config(s) => f.debug_tuple("Config").field(s).finish(),
            Self::Internal(s) => f.debug_tuple("Internal").field(s).finish(),
            Self::Validation(s, reason) => f
                .debug_tuple("Validation")
                .field(s)
                .field(&reason.as_str())
                .finish(),
            Self::LocalRefusal {
                provider,
                detail,
                reason,
            } => f
                .debug_struct("LocalRefusal")
                .field("provider", provider)
                .field("detail", &crate::sanitize_detail_for_log(detail))
                .field("reason", &reason.as_str())
                .finish(),
            Self::Streaming(s) => f.debug_tuple("Streaming").field(s).finish(),
            Self::NotImplemented(a, b) => {
                f.debug_tuple("NotImplemented").field(a).field(b).finish()
            }
            Self::CapabilityUnsupportedEverywhere { capability, lanes } => f
                .debug_struct("CapabilityUnsupportedEverywhere")
                .field("capability", capability)
                .field("lanes", lanes)
                .finish(),
            Self::LocallyUnavailable {
                reason,
                retry_after,
                stored_login,
            } => f
                .debug_struct("LocallyUnavailable")
                .field("reason", &reason.as_str())
                .field("retry_after", retry_after)
                .field("stored_login", stored_login)
                .finish(),
            Self::Io(e) => f.debug_tuple("Io").field(e).finish(),
            Self::Json(e) => f.debug_tuple("Json").field(e).finish(),
        }
    }
}

/// Boxed tail of [`Error::Upstream`]: the upstream correlation id, the
/// parsed body, the typed reason, the scope row and the client detail, one
/// pointer wide, allocated only when any of them is present.
/// Built only by the `Error::upstream*` constructors -- it has no public
/// constructor, so no struct literal outside this crate can build the variant
/// -- and a carried parse therefore always describes the variant's `body`.
/// Its `Debug` prints the request id only, never the parse or client detail.
pub struct UpstreamExtras(Option<Box<UpstreamExtrasInner>>);

/// Why an [`Error::Upstream`] was built with no usable answer from the
/// upstream.
#[derive(Clone, PartialEq, Eq)]
enum NoAnswer {
    /// The router's own per-attempt deadline expired.
    AttemptDeadline,
    /// The request could not be sent.
    Unreachable,
    /// The stream closed before its end.
    Cut,
    /// The reply was read and refused.
    Rejected(Box<ReplyDefect>),
    /// The stream closed before its end, after a frame that was refused.
    CutAfterRefusal(Box<ReplyDefect>),
}

#[derive(Default)]
struct UpstreamExtrasInner {
    request_id: Option<Box<str>>,
    parsed: Option<ParsedErrorBody>,
    reason: Option<UpstreamReason>,
    scope_row: Option<ScopeRow>,
    client_detail: Option<Box<str>>,
    no_answer: Option<NoAnswer>,
    /// How many leading bytes of the body hold no words of the provider.
    own_bytes: usize,
}

impl UpstreamExtrasInner {
    const fn is_empty(&self) -> bool {
        self.request_id.is_none()
            && self.parsed.is_none()
            && self.reason.is_none()
            && self.scope_row.is_none()
            && self.client_detail.is_none()
            && self.no_answer.is_none()
            && self.own_bytes == 0
    }
}

impl UpstreamExtras {
    /// Change the tail by `set`; one left with nothing in it is dropped.
    fn edit(&mut self, set: impl FnOnce(&mut UpstreamExtrasInner)) {
        let mut inner = self.0.take().unwrap_or_default();
        set(&mut inner);
        self.0 = (!inner.is_empty()).then_some(inner);
    }

    /// How many leading bytes of `body` a log line may always show.
    fn own_bytes(&self, body: &str) -> usize {
        match &self.0 {
            Some(inner) if inner.no_answer.is_some() => body.len(),
            Some(inner) => inner.own_bytes,
            None => 0,
        }
    }

    fn no_answer(&self) -> Option<&NoAnswer> {
        self.0.as_ref()?.no_answer.as_ref()
    }

    /// The upstream correlation id; see [`Error::upstream_request_id`].
    pub fn request_id(&self) -> Option<&str> {
        self.0.as_ref()?.request_id.as_deref()
    }

    /// The request id as a log line shows it: through
    /// [`crate::scrub_upstream_text`], then
    /// [`crate::upstream_label_for_log`].
    fn request_id_for_log(&self) -> Option<String> {
        let id = scrub_upstream_text(self.request_id()?);
        Some(crate::upstream_label_for_log(&id).into_owned())
    }

    /// The parsed body; see [`Error::parsed_body`].
    pub fn parsed(&self) -> Option<&ParsedErrorBody> {
        self.0.as_ref()?.parsed.as_ref()
    }

    /// The typed reason; see [`Error::upstream_reason`].
    pub fn reason(&self) -> Option<UpstreamReason> {
        self.0.as_ref()?.reason
    }

    /// The recognized scope row; see [`Error::scope_row`].
    pub fn scope_row(&self) -> Option<ScopeRow> {
        self.0.as_ref()?.scope_row
    }

    /// The unscrubbed client detail; see [`Error::client_detail`].
    pub fn client_detail(&self) -> Option<&str> {
        self.0.as_ref()?.client_detail.as_deref()
    }
}

impl fmt::Debug for UpstreamExtras {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpstreamExtras")
            .field("request_id", &self.request_id_for_log())
            .finish_non_exhaustive()
    }
}

/// Render an [`Error::Upstream`] `body` for `Debug`: the first
/// [`crate::MAX_LOG_BODY_EXCERPT`] chars, with a `... [truncated]` marker
/// when the body ran longer. Char-count truncation is fine here (the
/// excerpt is bounded to `MAX_LOG_BODY_EXCERPT` chars, a few KB at most);
/// the accompanying `body_len` field carries the true byte length.
///
/// An upstream error envelope can echo request fields back, so a body that
/// opens like JSON is redacted the way a traced body is (credential-named
/// keys and reasoning artifacts) and then scrubbed with
/// [`crate::scrub_upstream_value`] before excerpting. One that cannot be
/// redacted -- over [`crate::MAX_ERROR_BODY_BYTES`] (never parsed) or not
/// parseable (e.g. truncated) -- renders as a fixed marker, never a raw
/// prefix. Any other body is scrubbed whole with
/// [`crate::scrub_upstream_text`], then excerpted, so the cap never cuts a
/// credential short of its rule. The shape test and marker
/// are shared with [`crate::redact_error_body_text`].
///
/// With `ROUTECTL_LOG_REDACT_PROMPTS` on, what follows the first `own_bytes`
/// bytes shows as [`crate::hidden_error_text`] does.
fn body_debug_excerpt(body: &str, own_bytes: usize) -> String {
    body_debug_excerpt_with_flag(body, own_bytes, crate::log_safe::redact_enabled())
}

fn body_debug_excerpt_with_flag(body: &str, own_bytes: usize, redact_prompts: bool) -> String {
    use crate::log_safe::ErrorJsonBody;
    if redact_prompts && own_bytes < body.len() {
        let (own, words) = body.split_at_checked(own_bytes).unwrap_or(("", body));
        let hidden = crate::log_safe::hide_error_text(words);
        return excerpt_chars(&format!("{}{hidden}", scrub_upstream_text(own)));
    }
    match crate::log_safe::read_error_json_body(body) {
        ErrorJsonBody::NotJson => excerpt_chars(&crate::log_safe::scrub_marked_excerpt(body)),
        ErrorJsonBody::Unreadable(marker) => marker,
        ErrorJsonBody::Parsed(mut value) => {
            crate::log_safe::redact_in_place(&mut value, false);
            scrub_upstream_value(&mut value);
            excerpt_chars(&value.to_string())
        }
    }
}

fn excerpt_chars(body: &str) -> String {
    if body.chars().count() <= crate::MAX_LOG_BODY_EXCERPT {
        return body.to_string();
    }
    let mut excerpt = body
        .chars()
        .take(crate::MAX_LOG_BODY_EXCERPT)
        .collect::<String>();
    excerpt.push_str("... [truncated]");
    excerpt
}

// Convenience constructors used widely by provider impls.
impl Error {
    /// Construct an `Upstream` error with no reset hint or classifiers.
    pub fn upstream(provider: impl Into<String>, status: u16, body: impl Into<String>) -> Self {
        Self::upstream_full(provider, status, body, None, None, None)
    }

    /// Construct an `Upstream` error carrying a reset hint (e.g. a
    /// parsed `Retry-After` value). The router and circuit breaker read
    /// `retry_after` to decide how long to park the provider. Pass
    /// `None` to behave exactly like [`Error::upstream`].
    pub fn upstream_with_retry_after(
        provider: impl Into<String>,
        status: u16,
        body: impl Into<String>,
        retry_after: Option<std::time::Duration>,
    ) -> Self {
        Self::upstream_full(provider, status, body, retry_after, None, None)
    }

    /// Construct an `Upstream` error carrying the full classifier set:
    /// the reset hint plus the upstream `error.type` / `error.code`
    /// parsed from the response body. The ingress surfaces
    /// `upstream_type` / `upstream_code` so an SDK that branches on
    /// `error.type` (rate limit, context length, auth, ...) keeps the
    /// upstream signal rather than a generic collapse. Pass `None` for
    /// any field the upstream did not supply.
    pub fn upstream_full(
        provider: impl Into<String>,
        status: u16,
        body: impl Into<String>,
        retry_after: Option<std::time::Duration>,
        upstream_type: Option<String>,
        upstream_code: Option<String>,
    ) -> Self {
        let body = body.into();
        let parsed_body = ParsedErrorBody::parse(&body);
        Self::upstream_parts(
            provider.into(),
            status,
            body,
            parsed_body,
            retry_after,
            upstream_type,
            upstream_code,
        )
    }

    /// [`Error::upstream_full`] for a caller that already parsed the body:
    /// `body` carries its own parse ([`UpstreamBody::new`]), which is
    /// attached as-is, so the text is not parsed again and the carried parse
    /// is always the parse of the carried text.
    pub fn upstream_with_body(
        provider: impl Into<String>,
        status: u16,
        body: UpstreamBody,
        retry_after: Option<std::time::Duration>,
        upstream_type: Option<String>,
        upstream_code: Option<String>,
    ) -> Self {
        let (body, parsed_body) = body.into_parts();
        Self::upstream_parts(
            provider.into(),
            status,
            body,
            parsed_body,
            retry_after,
            upstream_type,
            upstream_code,
        )
    }

    fn upstream_parts(
        provider: String,
        status: u16,
        body: String,
        parsed_body: Option<ParsedErrorBody>,
        retry_after: Option<std::time::Duration>,
        upstream_type: Option<String>,
        upstream_code: Option<String>,
    ) -> Self {
        let mut extras = UpstreamExtras(None);
        extras.edit(|inner| inner.parsed = parsed_body);
        Self::Upstream {
            provider,
            status,
            body,
            retry_after,
            upstream_type: upstream_type.map(Into::into),
            upstream_code: upstream_code.map(Into::into),
            extras,
        }
    }

    /// Construct the status-0 `Upstream` error the router records when its
    /// own per-attempt deadline (`request_timeout_ms` or
    /// `stream_first_byte_timeout_ms`) expired before the provider answered.
    /// Not for a provider's own timeouts, which stay ordinary status-0
    /// errors. It renders and maps to a client exactly as [`Error::upstream`]
    /// with status 0 does; the classifier alone reads it as
    /// [`crate::failure_class::FailureClass::Timeout`].
    pub fn attempt_deadline(provider: impl Into<String>, body: impl Into<String>) -> Self {
        Self::unanswered(provider, body, NoAnswer::AttemptDeadline)
    }

    /// Construct the status-0 `Upstream` error for a request that could not
    /// be sent. `body` is the lane's own log text, read back through
    /// [`Error::unreachable_detail`]. Renders, classifies and maps to a
    /// client exactly as [`Error::upstream`] with status 0 does.
    pub fn unreachable(provider: impl Into<String>, body: impl Into<String>) -> Self {
        Self::unanswered(provider, body, NoAnswer::Unreachable)
    }

    /// Construct the status-0 `Upstream` error for a stream that closed before
    /// its end. Renders, classifies and maps to a client exactly as
    /// [`Error::upstream`] with status 0 does.
    pub fn upstream_cut(provider: impl Into<String>, body: impl Into<String>) -> Self {
        Self::unanswered(provider, body, NoAnswer::Cut)
    }

    /// Construct the status-0 `Upstream` error for a stream that closed before
    /// its end and whose last frame was refused for `defect`. Classifies as
    /// [`Error::upstream_cut`] does; the logs name `defect`.
    pub fn upstream_cut_after_refusal(
        provider: impl Into<String>,
        body: impl Into<String>,
        defect: ReplyDefect,
    ) -> Self {
        Self::unanswered(provider, body, NoAnswer::CutAfterRefusal(Box::new(defect)))
    }

    /// Construct the status-0 `Upstream` error for a reply routectl read and
    /// refused for `defect`. Renders and maps to a client exactly as
    /// [`Error::upstream`] with status 0 does, so `body` must quote no value
    /// of the reply; it is an [`Error::is_refused_reply`].
    pub fn upstream_rejected(
        provider: impl Into<String>,
        body: impl Into<String>,
        defect: ReplyDefect,
    ) -> Self {
        Self::unanswered(provider, body, NoAnswer::Rejected(Box::new(defect)))
    }

    fn unanswered(
        provider: impl Into<String>,
        body: impl Into<String>,
        no_answer: NoAnswer,
    ) -> Self {
        let mut err = Self::upstream(provider, 0, body);
        if let Self::Upstream { extras, .. } = &mut err {
            extras.edit(|inner| inner.no_answer = Some(no_answer));
        }
        err
    }

    /// The text given to [`Error::unreachable`]. `None` on every other
    /// error, status 0 included, whose text an upstream may have written.
    pub fn unreachable_detail(&self) -> Option<&str> {
        match self {
            Self::Upstream { body, extras, .. }
                if extras.no_answer() == Some(&NoAnswer::Unreachable) =>
            {
                Some(body)
            }
            _ => None,
        }
    }

    /// Whether this error was built by [`Error::attempt_deadline`]. `false`
    /// on any other variant and on every other `Upstream` error, whatever
    /// its status or text.
    pub(crate) fn is_attempt_deadline(&self) -> bool {
        match self {
            Self::Upstream { extras, .. } => extras.no_answer() == Some(&NoAnswer::AttemptDeadline),
            _ => false,
        }
    }

    /// Attach an upstream provider correlation id (lifted from the response
    /// headers) to an `Upstream` error, returning the updated error. A no-op
    /// on any other variant, so a mapper can chain it unconditionally after
    /// building the error. Pass `None` to leave the id unset. Kept as a
    /// post-construction step (rather than a parameter on every `Upstream`
    /// constructor) so only the mappers that read an upstream HTTP response
    /// populate it; every other construction site stays `None` untouched.
    #[must_use]
    pub fn with_upstream_request_id(mut self, id: Option<String>) -> Self {
        if let Self::Upstream { extras, .. } = &mut self {
            extras.edit(|inner| inner.request_id = id.map(Into::into));
        }
        self
    }

    /// Attach the typed reason an upstream gave for the rejection, returning
    /// the updated error. A no-op on any other variant, so a mapper can chain
    /// it unconditionally. Pass `None` to leave the error unclassified.
    #[must_use]
    pub fn with_upstream_reason(mut self, reason: Option<UpstreamReason>) -> Self {
        if let Self::Upstream { extras, .. } = &mut self {
            extras.edit(|inner| inner.reason = reason);
        }
        self
    }

    /// Attach the recognized upstream pattern that sets how far the failure
    /// reaches, returning the updated error. A no-op on any other variant, so
    /// a mapper can chain it unconditionally. Pass `None` to leave the
    /// failure unrecognized (target scope).
    #[must_use]
    pub fn with_scope_row(mut self, scope_row: Option<ScopeRow>) -> Self {
        if let Self::Upstream { extras, .. } = &mut self {
            extras.edit(|inner| inner.scope_row = scope_row);
        }
        self
    }

    /// Attach the upstream's own rejection text for the client message,
    /// recognized by a lane in a body with no `error` object, returning the
    /// updated error. A no-op on any other variant.
    #[must_use]
    pub fn with_client_detail(mut self, detail: Option<String>) -> Self {
        if let Self::Upstream { extras, .. } = &mut self {
            extras.edit(|inner| inner.client_detail = detail.map(Into::into));
        }
        self
    }

    /// Say that the first `bytes` bytes of an `Upstream` error's body hold no
    /// words of the provider: text routectl wrote, or a label it checked. A
    /// log line shows them whatever `ROUTECTL_LOG_REDACT_PROMPTS` says. A
    /// no-op on any other variant.
    #[must_use]
    pub fn with_own_words(mut self, bytes: usize) -> Self {
        if let Self::Upstream { extras, .. } = &mut self {
            extras.edit(|inner| inner.own_bytes = bytes);
        }
        self
    }

    /// Construct an `Upstream` error whose whole `body` is text routectl
    /// wrote ([`Error::with_own_words`]).
    pub fn upstream_own(provider: impl Into<String>, status: u16, body: impl Into<String>) -> Self {
        let body = body.into();
        let bytes = body.len();
        Self::upstream(provider, status, body).with_own_words(bytes)
    }

    /// The text attached by [`Error::with_client_detail`], raw and untrusted:
    /// scrub, filter and bound it before it reaches a client. For the client
    /// message only, never evidence for classifying or learning from the
    /// failure, and absent from Display and Debug.
    pub fn client_detail(&self) -> Option<&str> {
        match self {
            Self::Upstream { extras, .. } => extras.client_detail(),
            _ => None,
        }
    }

    /// The recognized upstream pattern attached by [`Error::with_scope_row`].
    /// `None` on any other variant, or when the failure is unrecognized,
    /// which reads as target scope.
    pub fn scope_row(&self) -> Option<ScopeRow> {
        match self {
            Self::Upstream { extras, .. } => extras.scope_row(),
            _ => None,
        }
    }

    /// The typed reason a credential was rejected for: the one attached by
    /// [`Error::with_upstream_reason`], or the one an [`Error::Credential`]
    /// carries. `None` on any other variant, or when the rejection is
    /// unclassified.
    pub fn upstream_reason(&self) -> Option<UpstreamReason> {
        match self {
            Self::Upstream { extras, .. } => extras.reason(),
            Self::Credential { reason, .. } => Some(*reason),
            _ => None,
        }
    }

    /// The upstream provider's own correlation id lifted from the response
    /// headers (first present of `x-request-id`, `x-oai-request-id`,
    /// `cf-ray`). Surfaced by the ingress on a client-facing
    /// `x-upstream-request-id` header so a caller can quote it to vendor
    /// support. `None` on any other variant, when the upstream sent no such
    /// header, or when the error was built without an upstream HTTP response.
    pub fn upstream_request_id(&self) -> Option<&str> {
        match self {
            Self::Upstream { extras, .. } => extras.request_id(),
            _ => None,
        }
    }

    /// The single capped JSON parse of an `Upstream` error's `body`
    /// (the one [`UpstreamBody::new`] makes), attached by every `upstream*`
    /// constructor so consumers never parse `body` again. `None` on any other
    /// variant, or when `body` is not JSON, is over
    /// [`crate::MAX_ERROR_BODY_BYTES`], or does not parse.
    pub fn parsed_body(&self) -> Option<&ParsedErrorBody> {
        match self {
            Self::Upstream { extras, .. } => extras.parsed(),
            _ => None,
        }
    }

    /// Whether a stored login is the cause of this error, so that
    /// `routectl doctor` is where to look.
    pub const fn is_stored_login_failure(&self) -> bool {
        matches!(
            self,
            Self::StoredLogin(_)
                | Self::Credential { .. }
                | Self::LocallyUnavailable {
                    stored_login: true,
                    ..
                }
        )
    }

    /// Why routectl refused the request locally: the reason an
    /// [`Error::Validation`], [`Error::LocalRefusal`] or
    /// [`Error::NormalizeRequest`] carries, and
    /// [`RefusalReason::Unparseable`] for an [`Error::Json`]. `None` on
    /// every other variant.
    pub const fn refusal_reason(&self) -> Option<RefusalReason> {
        match self {
            Self::Validation(_, reason)
            | Self::LocalRefusal { reason, .. }
            | Self::NormalizeRequest(_, _, reason) => Some(*reason),
            Self::Json(_) => Some(RefusalReason::Unparseable),
            _ => None,
        }
    }

    /// Construct a `NormalizeRequest` error for the named provider,
    /// refused for `reason`.
    pub fn normalize_request(
        provider: impl Into<String>,
        msg: impl Into<String>,
        reason: RefusalReason,
    ) -> Self {
        Self::NormalizeRequest(provider.into(), msg.into(), reason)
    }

    /// Construct a [`Error::CapabilityUnsupportedEverywhere`] for
    /// `capability`, refused by every one of `lanes`.
    pub fn capability_unsupported_everywhere(
        capability: impl Into<String>,
        lanes: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self::CapabilityUnsupportedEverywhere {
            capability: capability.into().into_boxed_str(),
            lanes: lanes
                .into_iter()
                .map(|lane| lane.into().into_boxed_str())
                .collect(),
        }
    }

    /// Construct a `NormalizeResponse` error for the named provider. Give a
    /// [`ReplyDefect`] for a reply that was read and refused, and
    /// [`ReplyFault::cut`] for one whose bytes stopped before its end. Any
    /// other text is a refusal too, of a cause only the text tells.
    pub fn normalize_response(provider: impl Into<String>, fault: impl Into<ReplyFault>) -> Self {
        Self::NormalizeResponse(provider.into(), fault.into())
    }

    /// Construct a `Streaming` error of no more precise cause. `text` reaches
    /// the logs, so it must quote no value of the reply.
    pub fn streaming(text: impl Into<ReplyFault>) -> Self {
        Self::Streaming(text.into())
    }

    /// Construct a `Streaming` error for a stream whose bytes stopped before
    /// its end.
    pub fn stream_cut(text: impl Into<String>) -> Self {
        Self::Streaming(ReplyFault::cut(text))
    }

    /// Construct a `Streaming` error for a chunk routectl refused for
    /// `defect`. A client may read `text`; the logs show `defect` alone.
    pub fn stream_rejected(text: impl Into<String>, defect: ReplyDefect) -> Self {
        Self::Streaming(ReplyFault::rejected(text, defect))
    }

    /// What was wrong with the reply this error refused. `None` on an error
    /// of any other cause, and on a refusal nothing more is known of.
    pub fn reply_defect(&self) -> Option<&ReplyDefect> {
        match self {
            Self::Streaming(fault) | Self::NormalizeResponse(_, fault) => fault.defect(),
            Self::Upstream { extras, .. } => match extras.no_answer() {
                Some(NoAnswer::Rejected(defect) | NoAnswer::CutAfterRefusal(defect)) => {
                    Some(defect)
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether the provider's reply arrived and routectl could not accept it.
    /// `false` for a reply that was cut, a limit of routectl's own, and an
    /// error the provider reported.
    pub fn is_refused_reply(&self) -> bool {
        match self {
            Self::NormalizeResponse(_, fault) => !fault.is_cut(),
            Self::Streaming(fault) => fault.defect().is_some(),
            Self::Upstream { extras, .. } => {
                matches!(extras.no_answer(), Some(NoAnswer::Rejected(_)))
            }
            _ => false,
        }
    }

    /// Whether the provider sent something routectl could not accept, whatever
    /// became of the reply. Says what happened, for an account of it;
    /// [`Error::is_refused_reply`] decides how a request goes on. They differ
    /// on [`Error::upstream_cut_after_refusal`]: its last frame was refused,
    /// and the stream is still handled as one that was cut.
    pub fn is_unreadable_reply(&self) -> bool {
        self.is_refused_reply() || self.reply_defect().is_some()
    }

    /// How a stream that ended in this error failed.
    pub fn stream_failure_kind(&self) -> StreamFailureKind {
        if self.reply_defect().is_some() {
            return StreamFailureKind::RejectedChunk;
        }
        match self {
            Self::Streaming(fault) | Self::NormalizeResponse(_, fault) if fault.is_cut() => {
                StreamFailureKind::ConnectionCut
            }
            Self::Upstream { extras, .. } => match extras.no_answer() {
                None => StreamFailureKind::ProviderError,
                Some(NoAnswer::Cut) => StreamFailureKind::ConnectionCut,
                Some(_) => StreamFailureKind::Other,
            },
            _ => StreamFailureKind::Other,
        }
    }
}

#[cfg(test)]
#[path = "error_reason_tests.rs"]
mod reason_tests;

#[cfg(test)]
#[path = "error_refusal_tests.rs"]
mod refusal_tests;

#[cfg(test)]
#[path = "error_tests.rs"]
mod tests;
