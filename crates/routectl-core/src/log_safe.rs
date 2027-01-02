//! Log-safe rendering of client-controlled strings.
//!
//! Tracing's default `fmt` subscriber writes structured fields with their
//! Display impl directly into the formatted line. A field value that
//! contains `\n`, `\r`, or ANSI escape sequences will appear in the log
//! output verbatim -- which lets a malicious caller inject fake log
//! lines, hide subsequent output behind ANSI cursor manipulation, or
//! pad a span field beyond any sane size. `sanitize_for_log` filters
//! non-printable bytes (replacing them with `?` so operators see
//! filtering happened) and caps length so a 1MB field can't bloat
//! every log line.
//!
//! Use everywhere a client-controlled string flows into a tracing
//! field: span fields on `#[instrument(... fields(x = %y))]`,
//! `tracing::info!(x = %y, ...)` calls, or anywhere the value reaches
//! the configured subscriber.
//!
//! ## Triage-tracing surfaces (4 directions)
//!
//! For request-body diagnosis there are four helpers, each gated on
//! `tracing::Level::TRACE` so the default `info` level pays nothing:
//!
//! - [`trace_ingress_body`]          -- direction 1: client -> routectl
//! - [`trace_outgoing_body`]         -- direction 2: routectl -> upstream
//! - [`trace_upstream_success_body`] -- direction 3: upstream -> routectl (2xx)
//! - [`trace_egress_body`]           -- direction 4: routectl -> client
//! - [`trace_stream_summary`]        -- one-line SSE termination summary (NOT per-chunk)
//!
//! Plus 4xx/5xx error bodies via [`debug_upstream_error_body`] at DEBUG.
//! With prompt redaction on, a line about an error a provider reports shows its
//! words as their length ([`hidden_error_text`]). The trace of a 200 reply does
//! so only where the reply reports the error in a known place.
//!
//! All four body helpers redact reasoning-replay carry artifacts
//! (`encrypted_content`, a `type:"thinking"` block's `signature`, a
//! `type:"redacted_thinking"` block's `data`, and a `type:"reasoning"`
//! item's `id`) UNCONDITIONALLY -- these opaque blobs and upstream item
//! ids must never reach a trace body at any level, independent of the
//! prompt-redaction knob. On top of that, they honor
//! `ROUTECTL_LOG_REDACT_PROMPTS=1`: when set, [`redact_prompts_in`]
//! strips known prompt fields (text blocks, tool_use input,
//! instructions, refusal blocks, image data URIs, Bedrock Converse
//! `toolUse.input` and `toolResult.content[*].json`) and replaces them
//! with `<redacted len=N>` while preserving structural fields (model,
//! tools, sampling params, finish_reason, usage). Best-effort: the
//! walker is keyed off known wire shapes and an unknown shape can still
//! leak. Operators flipping TRACE in a sensitive environment should set
//! the redact knob.
//!
//! ## Helper arg shapes
//!
//! Note the asymmetry: ingress / egress helpers take 2 args (the
//! ingress dialect carries one identifier); upstream helpers take 3
//! (provider-kind + provider-id):
//!
//! ```ignore
//! trace_ingress_body(ingress, body)               // direction 1
//! trace_outgoing_body(provider_kind, id, body)    // direction 2
//! trace_upstream_success_body(provider_kind, id, body) // direction 3
//! trace_egress_body(ingress, body)                // direction 4
//! ```
//!
//! ## Side-channel caveat
//!
//! The `<redacted len=N>` placeholder reveals the char count of the
//! original content. For short fixed-vocabulary prompts (e.g. "yes"
//! vs "no" tool confirmations), the length alone disambiguates the
//! prompt. Operators with strict confidentiality requirements should
//! treat redacted traces as a length-leaking side channel rather
//! than as fully sanitized output.

use crate::wire_check::{KeyScope, keyword_scope};

/// Maximum number of *characters* (not bytes) emitted into a log
/// field. Anything past this is silently truncated. 256 chars is
/// large enough to fit any legitimate model id, alias name, or
/// request id, while still preventing megabyte-sized payloads from
/// bloating every log line.
const MAX: usize = 256;

/// Core sanitizer: replace every non-printable-ASCII char with `?`,
/// capped at `cap` characters. Spaces are preserved. Used by both
/// [`sanitize_for_log`] (256-char cap) and [`debug_upstream_error_body`]
/// (4 KB cap) so the control-char stripping logic lives in one place.
fn sanitize_capped(s: &str, cap: usize) -> String {
    let mut out = String::with_capacity(s.len().min(cap));
    for c in s.chars().take(cap) {
        if c.is_ascii_graphic() || c == ' ' {
            out.push(c);
        } else {
            // Visible placeholder so operators see something was
            // filtered without us re-emitting the byte.
            out.push('?');
        }
    }
    out
}

/// Sanitize a client-controlled string for inclusion in a tracing
/// field or log message. Replaces every non-printable-ASCII char with
/// `?` and caps total length at `MAX` characters. Spaces are
/// preserved (single-line log fields commonly contain them).
///
/// Returns an owned `String`; the caller passes it to tracing via
/// `%sanitized` (Display) so the formatted output already carries
/// the sanitized form.
pub fn sanitize_for_log(s: &str) -> String {
    sanitize_capped(s, MAX)
}

/// Variant of [`sanitize_for_log`] taking an explicit CHARACTER cap, for a
/// one-line operator-facing surface whose legitimate messages run past the
/// 256-char log-field budget -- a config validator error quoting a TOML key
/// plus its remediation sentence reaches ~320 chars, and the default cap
/// would truncate a benign message to buy nothing. The control-char / ANSI
/// filtering is identical; only the length ceiling moves, so the caller
/// still bounds the line rather than printing unbounded operator input.
pub fn sanitize_for_log_with_cap(s: &str, cap: usize) -> String {
    sanitize_capped(s, cap)
}

/// Longest accepted provider name, in bytes. It sits far above any name a
/// config author writes by hand. Config validation refuses a longer name, and
/// [`render_operator_name`] never prints one.
pub const MAX_PROVIDER_NAME_BYTES: usize = 128;

const ESC: char = '\u{1b}';
const C1_CSI: char = '\u{9b}';

/// Render an operator-written name (a provider, pool or model key) for a
/// terminal line: every [`is_hidden_or_control`] character is removed (C0,
/// C1, DEL, bidirectional and zero-width format characters among them), and
/// an ESC or C1 CSI takes the control sequence it introduces with it, so the
/// name cannot move the cursor, recolor the rest of the line, or reorder or
/// hide what is shown. Other characters, non-ASCII included, pass through
/// unchanged.
///
/// A name longer than [`MAX_PROVIDER_NAME_BYTES`] (counted on the raw bytes)
/// renders as a placeholder stating its length and none of its content.
pub fn render_operator_name(name: &str) -> std::borrow::Cow<'_, str> {
    if name.len() > MAX_PROVIDER_NAME_BYTES {
        return std::borrow::Cow::Owned(format!("<{}-byte name withheld>", name.len()));
    }
    render_operator_text(name)
}

/// The character rule of [`render_operator_name`] with no length ceiling,
/// for a caller that bounds the rendered text itself (a dotted key path
/// built from several names).
pub fn render_operator_text(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.chars().any(is_hidden_or_control) {
        return std::borrow::Cow::Borrowed(text);
    }
    std::borrow::Cow::Owned(strip_terminal_controls(text))
}

fn strip_terminal_controls(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut chars = name.chars().peekable();
    while let Some(c) = chars.next() {
        let opens_csi = match c {
            ESC => chars.next_if_eq(&'[').is_some(),
            C1_CSI => true,
            _ => false,
        };
        if opens_csi {
            skip_csi_body(&mut chars);
        } else if !is_hidden_or_control(c) {
            out.push(c);
        }
    }
    out
}

/// Inclusive code point ranges of [`is_hidden_or_control`], sorted and
/// non-overlapping: the union of general categories Cc, Cf, Zl and Zp
/// (`extracted/DerivedGeneralCategory.txt`), `Default_Ignorable_Code_Point`
/// (`DerivedCoreProperties.txt`), and the interlinear annotation controls
/// U+FFF9..U+FFFB, from the Unicode 18.0.0 UCD.
const HIDDEN_OR_CONTROL_RANGES: &[(u32, u32)] = &[
    (0x0000, 0x001F),
    (0x007F, 0x009F),
    (0x00AD, 0x00AD),
    (0x034F, 0x034F),
    (0x0600, 0x0605),
    (0x061C, 0x061C),
    (0x06DD, 0x06DD),
    (0x070F, 0x070F),
    (0x0890, 0x0891),
    (0x08E2, 0x08E2),
    (0x115F, 0x1160),
    (0x17B4, 0x17B5),
    (0x180B, 0x180F),
    (0x200B, 0x200F),
    (0x2028, 0x202E),
    (0x2060, 0x206F),
    (0x3164, 0x3164),
    (0xFE00, 0xFE0F),
    (0xFEFF, 0xFEFF),
    (0xFFA0, 0xFFA0),
    (0xFFF0, 0xFFFB),
    (0x110BD, 0x110BD),
    (0x110CD, 0x110CD),
    (0x13430, 0x1343F),
    (0x1BCA0, 0x1BCA3),
    (0x1D173, 0x1D17A),
    (0xE0000, 0xE0FFF),
];

const _: () = {
    let ranges = HIDDEN_OR_CONTROL_RANGES;
    let mut i = 0;
    while i < ranges.len() {
        assert!(ranges[i].0 <= ranges[i].1, "a range ends before it starts");
        assert!(
            i == 0 || ranges[i - 1].1 < ranges[i].0,
            "ranges must be ascending and must not overlap"
        );
        i += 1;
    }
};

/// Whether `c` is a control, format, line or paragraph separator, or
/// default-ignorable character: one that can break a line or a record,
/// drive the terminal, reorder the text around it, or print as nothing.
/// Covers the Unicode general categories Cc, Cf, Zl and Zp, every
/// `Default_Ignorable_Code_Point`, and U+FFF9..U+FFFB.
pub fn is_hidden_or_control(c: char) -> bool {
    let c = u32::from(c);
    let after = HIDDEN_OR_CONTROL_RANGES.partition_point(|&(lo, _)| lo <= c);
    after > 0 && c <= HIDDEN_OR_CONTROL_RANGES[after - 1].1
}

/// Consume a CSI's parameter and intermediate bytes (0x20-0x3F) and its final
/// byte (0x40-0x7E). A sequence cut short by any other character ends there,
/// and that character is rendered on its own.
fn skip_csi_body(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while chars.next_if(|c| matches!(c, ' '..='?')).is_some() {}
    chars.next_if(|c| matches!(c, '@'..='~'));
}

/// Log-safe rendering for a client-controlled string that MAY embed raw
/// request content -- e.g. a normalization-error `detail` that formats a
/// malformed request fragment (a tool_use block, a content part) into its
/// message. Always control-char-filtered and length-capped via
/// [`sanitize_for_log`]; that cap bounds size and blocks log injection but
/// does NOT redact a secret or prompt sitting within the first `MAX`
/// chars. When `ROUTECTL_LOG_REDACT_PROMPTS=1` the content is instead
/// collapsed to a `<redacted len=N>` marker so embedded user content never
/// reaches the log line -- same length-side-channel caveat as
/// [`redact_prompts_in`].
pub fn sanitize_detail_for_log(s: &str) -> String {
    sanitize_detail_with_flag(s, redact_enabled())
}

/// Flag-taking core of [`sanitize_detail_for_log`], split out so both
/// branches are unit-testable without touching the process-global
/// `ROUTECTL_LOG_REDACT_PROMPTS` `OnceLock`.
pub(crate) fn sanitize_detail_with_flag(s: &str, redact: bool) -> String {
    if redact {
        redacted_text(s)
    } else {
        sanitize_for_log(s)
    }
}

/// Trim and sanitize an upstream error body for inclusion in routectl's
/// error envelope or `body_excerpt=...` log fields. If the upstream
/// returned HTML (a marketing 404 page from a misconfigured base_url,
/// a CDN error page, etc.), strip it down to a short marker rather
/// than dumping kilobytes of markup. Otherwise a body over
/// [`crate::MAX_LOG_BODY_EXCERPT`] is scrubbed, then truncated to that many
/// characters with a `... [truncated]` tail (see
/// [`sanitize_upstream_body_with_cap`] for the order). Used by openai_compat, anthropic_api, and bedrock so
/// operators see consistent excerpt shapes when grepping `body_excerpt`
/// across providers.
pub fn sanitize_upstream_body(body: &str) -> String {
    sanitize_upstream_body_with_cap(body, crate::MAX_LOG_BODY_EXCERPT)
}

/// Extract the human-readable error message from a 4xx/5xx upstream
/// body. Tries the standard `{"error":{"message":"..."}}` shape that
/// OpenAI Chat Completions, OpenAI Responses, and Anthropic Messages
/// all use. Falls back to a sanitized excerpt of the raw body when
/// the shape doesn't match.
///
/// Operators reading `body_excerpt=...` log fields then see a clean
/// error string ("Incorrect API key provided") instead of the JSON
/// envelope ("{\"error\":{\"message\":\"Incorrect API key provided\",...}").
/// Bedrock uses a different AWS-shaped envelope (`/message` or
/// `/Message`) and keeps its own bespoke extractor; this helper is
/// for the OpenAI / Anthropic family.
pub fn extract_upstream_message(body_text: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body_text)
        .ok()
        .as_ref()
        .and_then(|v| v.pointer("/error/message"))
        .and_then(serde_json::Value::as_str)
        .map_or_else(
            || sanitize_upstream_body(&redact_error_body_text(body_text)),
            str::to_string,
        )
}

/// The form of an upstream error body that an error carries and a client
/// reads. A body that parses as JSON within
/// [`crate::MAX_ERROR_BODY_BYTES`] has its credential-named keys and
/// reasoning artifacts redacted and is re-serialized. It never depends on
/// `ROUTECTL_LOG_REDACT_PROMPTS`, so a log line goes through
/// [`hidden_error_text`] first. Call it BEFORE truncating: a truncated prefix
/// no longer parses.
///
/// A body that opens like JSON but cannot be redacted (over the cap, or
/// not parseable) becomes a fixed `(json body, N bytes, not excerpted)`
/// marker, so no raw prefix of it can be cut into a log field. The marker
/// opens with none of `<`, `{`, `[`, so no later sanitizer or excerpt
/// re-labels it. The
/// classifiers that re-parse a stored body lose nothing: they refuse a
/// body over the same cap and cannot read an unparseable one either.
///
/// Returned unchanged (borrowed): a body that does not open like JSON, and
/// a JSON body with no credential-named key that the redaction left
/// untouched, so clean bodies keep their original formatting.
pub fn redact_error_body_text(body: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    match read_error_json_body(body) {
        ErrorJsonBody::NotJson => Cow::Borrowed(body),
        ErrorJsonBody::Unreadable(marker) => Cow::Owned(marker),
        ErrorJsonBody::Parsed(parsed) => redact_parsed_error_body(body, &parsed),
    }
}

/// The [`redact_error_body_text`] result for a `body` already parsed into
/// `parsed`: `body` itself when it has no credential-named key and redaction
/// changes nothing, else the re-serialized redacted value. An unchanged value
/// alone does not clear `body`: JSON text can hold a key more than once, and
/// `parsed` has only the last one.
pub fn redact_parsed_error_body<'a>(
    body: &'a str,
    parsed: &serde_json::Value,
) -> std::borrow::Cow<'a, str> {
    let mut redacted = parsed.clone();
    redact_in_place(&mut redacted, false);
    if &redacted == parsed && !holds_credential_key(parsed) {
        std::borrow::Cow::Borrowed(body)
    } else {
        std::borrow::Cow::Owned(redacted.to_string())
    }
}

/// What a log line shows of `text`, an error a provider wrote, when
/// `ROUTECTL_LOG_REDACT_PROMPTS` is on; `None` when it is off and the line
/// shows the text by its own rules.
///
/// A JSON body is written anew with every string as its length, except the
/// members that classify the error (its type, code, field and status) while
/// they read like a label and stand on the body, its `error` object or a fault
/// either names. In a body that is a list they stand on the objects directly in
/// it and on their `error` objects. Any other text is its length.
#[must_use]
pub fn hidden_error_text(text: &str) -> Option<String> {
    redact_enabled().then(|| hide_error_text(text))
}

/// The flag-free core of [`hidden_error_text`].
pub(crate) fn hide_error_text(text: &str) -> String {
    match read_error_json_body(text) {
        ErrorJsonBody::Parsed(mut value) => {
            redact_in_place(&mut value, true);
            hide_error_words(&mut value, ErrorPart::Body);
            crate::scrub_upstream_value(&mut value);
            value.to_string()
        }
        ErrorJsonBody::Unreadable(marker) => marker,
        ErrorJsonBody::NotJson if text.trim().is_empty() || is_size_marker(text) => text.to_owned(),
        ErrorJsonBody::NotJson => html_error_marker(text).unwrap_or_else(|| redacted_text(text)),
    }
}

/// [`crate::upstream_text_for_log`] of `text`, or of what
/// [`hidden_error_text`] leaves of it.
#[must_use]
pub fn upstream_words_for_log(text: &str) -> String {
    crate::upstream_text_for_log(hidden_error_text(text).as_deref().unwrap_or(text))
}

/// `label`, the type, code or field name a provider gave an error, as a log
/// line shows it: with `ROUTECTL_LOG_REDACT_PROMPTS` on, one that does not
/// read like a label is its length.
#[must_use]
pub fn upstream_label_for_log(label: &str) -> std::borrow::Cow<'_, str> {
    if redact_enabled() && !label.is_empty() && !classifies_an_error(label) {
        redacted_text(label).into()
    } else {
        label.into()
    }
}

/// The members of an error body that say what kind of error it is.
const CLASSIFYING_MEMBERS: [&str; 5] = ["type", "__type", "code", "param", "status"];

/// What a DEBUG line shows of `error`, the failed typed read of a member of a
/// reply. Its text can quote the value, so with `ROUTECTL_LOG_REDACT_PROMPTS`
/// on the line shows the `defect` instead.
pub fn failed_read_for_log(
    error: &serde_json::Error,
    defect: impl FnOnce() -> crate::ReplyDefect,
) -> String {
    if redact_enabled() {
        defect().to_string()
    } else {
        crate::upstream_text_for_log(&error.to_string())
    }
}

/// Whether `text` can be an error's type, code, field or status:
/// [`looks_like_a_label`], and the `#` of an AWS type and the brackets of a
/// field path.
fn classifies_an_error(text: &str) -> bool {
    looks_like_a_label(&text.replace(['#', '[', ']'], "_"))
}

/// The members of an error that hold the single faults it is made of: a list of
/// them, or one as an object.
const FAULT_MEMBERS: [&str; 3] = ["errors", "detail", "details"];

/// Where a value stands in an error, which decides the members whose labels
/// stay readable.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ErrorPart {
    /// The whole body.
    Body,
    /// An object directly in a body that is a list.
    ListedBody,
    /// The `error` object of a body or a reply.
    Error,
    /// One of the faults an error names.
    Fault,
    /// The `stop_details` of a reply.
    StopDetails,
    /// Anything below, an echoed request included. No label stays.
    Below,
}

impl ErrorPart {
    fn keeps_label(self, key: &str) -> bool {
        match self {
            Self::Body | Self::ListedBody | Self::Error | Self::Fault => {
                CLASSIFYING_MEMBERS.contains(&key)
            }
            Self::StopDetails => matches!(key, "type" | "category"),
            Self::Below => false,
        }
    }

    /// The part `entry` is, the member `key` of an object that is this part.
    fn member(self, key: &str, entry: &serde_json::Value) -> Self {
        match self {
            Self::Body if key == "error" => Self::of_error(entry),
            Self::Body | Self::Error if FAULT_MEMBERS.contains(&key) => Self::Fault,
            Self::ListedBody if key == "error" && entry.is_object() => Self::Fault,
            _ => Self::Below,
        }
    }

    /// The part `entry` is, an element of a list that is this part.
    fn element(self, entry: &serde_json::Value) -> Self {
        match self {
            Self::Body if entry.is_object() => Self::ListedBody,
            Self::Fault if entry.is_object() => Self::Fault,
            _ => Self::Below,
        }
    }

    /// The part an `error` member is.
    fn of_error(entry: &serde_json::Value) -> Self {
        if entry.is_array() {
            Self::Fault
        } else {
            Self::Error
        }
    }
}

/// Hide every string of `v`, which is `part` of an error, but the labels that
/// part keeps. An object with a name that is not label-shaped goes whole: such
/// a name is data.
fn hide_error_words(v: &mut serde_json::Value, part: ErrorPart) {
    match v {
        serde_json::Value::String(text) => *text = redacted_text(text),
        serde_json::Value::Array(elems) => {
            for elem in elems {
                let part = part.element(elem);
                hide_error_words(elem, part);
            }
        }
        serde_json::Value::Object(map) if !map.keys().all(|key| names_a_member(key)) => {
            *v = redacted_object();
        }
        serde_json::Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                let stays =
                    part.keeps_label(key) && value.as_str().is_some_and(classifies_an_error);
                if !stays {
                    let below = part.member(key, value);
                    hide_error_words(value, below);
                }
            }
        }
        _ => {}
    }
}

/// Whether `key` can be the name of a member of an error, `@type` included.
fn names_a_member(key: &str) -> bool {
    looks_like_a_label(key.strip_prefix('@').unwrap_or(key))
}

/// Whether `text` is one of the markers that stand for a body and give its
/// size, which an excerpt carried in place of the body can be.
fn is_size_marker(text: &str) -> bool {
    [
        ("(json body, ", " bytes, not excerpted)"),
        ("<html error page, ", " bytes>"),
    ]
    .iter()
    .any(|(open, close)| {
        text.strip_prefix(open)
            .and_then(|rest| rest.strip_suffix(close))
            .is_some_and(|size| !size.is_empty() && size.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// A reply as its body trace shows it: [`redact_prompts_with_flag`], and with
/// `enabled` also what a provider says of an error or a refusal in it
/// ([`hide_errors_in`]) and the pages a Chat reply lists at its top level under
/// `images` or `web_search`.
pub(crate) fn redact_reply_with_flag(body: &serde_json::Value, enabled: bool) -> serde_json::Value {
    let mut reply = redact_prompts_with_flag(body, enabled);
    if enabled {
        for key in ["images", "web_search"] {
            if let Some(pages) = reply.get_mut(key).filter(|pages| pages.is_array()) {
                redact_page_text(pages);
            }
        }
        if reply.get("type").and_then(serde_json::Value::as_str) == Some("error") {
            hide_error_words(&mut reply, ErrorPart::Body);
        }
        if let Some(faults) = reply.get_mut("errors").filter(|faults| faults.is_array()) {
            hide_error_words(faults, ErrorPart::Fault);
        }
        hide_errors_in(&mut reply);
    }
    reply
}

/// [`hide_error_words`] on every `error` and `stop_details` below `v`, and on
/// the sentences a Gemini reply gives for how it ended or why it was blocked,
/// in either spelling. The tools and text
/// settings a Responses reply repeats are the client's schemas, where `error`
/// can name a property.
fn hide_errors_in(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Array(elems) => elems.iter_mut().for_each(hide_errors_in),
        serde_json::Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                match snake_case(key).as_ref() {
                    "error" => {
                        let part = ErrorPart::of_error(value);
                        hide_error_words(value, part);
                    }
                    "stop_details" => hide_error_words(value, ErrorPart::StopDetails),
                    "finish_message" | "block_reason_message" => {
                        hide_error_words(value, ErrorPart::Below);
                    }
                    "tools" | "text" => {}
                    _ => hide_errors_in(value),
                }
            }
        }
        _ => {}
    }
}

/// How an upstream error body reads for log redaction.
pub(crate) enum ErrorJsonBody {
    /// Does not open like JSON; excerpt it as text.
    NotJson,
    /// Opens like JSON and parsed within the cap.
    Parsed(serde_json::Value),
    /// Opens like JSON but is over the cap or unparseable; carries the
    /// fixed marker to render in its place.
    Unreadable(String),
}

/// Classify an upstream error body for log redaction. "Opens like JSON"
/// means `{` or `[` after leading whitespace and an optional UTF-8 BOM,
/// which is also stripped before parsing. A body over
/// [`crate::MAX_ERROR_BODY_BYTES`] is never parsed.
pub(crate) fn read_error_json_body(body: &str) -> ErrorJsonBody {
    let unbommed = body.trim_start().trim_start_matches('\u{feff}');
    let trimmed = unbommed.trim_start();
    if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return ErrorJsonBody::NotJson;
    }
    let parsed = (body.len() <= crate::MAX_ERROR_BODY_BYTES)
        .then(|| {
            #[cfg(any(test, feature = "test-utils"))]
            CAPPED_PARSE_COUNT.with(|n| n.set(n.get() + 1));
            serde_json::from_str::<serde_json::Value>(trimmed).ok()
        })
        .flatten();
    match parsed {
        Some(value) => ErrorJsonBody::Parsed(value),
        None => {
            ErrorJsonBody::Unreadable(format!("(json body, {} bytes, not excerpted)", body.len()))
        }
    }
}

// Thread-local so concurrently running tests never see each other's parses.
// That makes it valid only for a synchronous span on one thread: across an
// `.await` a multi-threaded runtime can resume the task on another thread, so
// an async test that counts parses needs a synchronized counter or an
// injected hook instead.
#[cfg(any(test, feature = "test-utils"))]
thread_local! {
    static CAPPED_PARSE_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times [`read_error_json_body`] has invoked the JSON parser on
/// this thread.
#[cfg(any(test, feature = "test-utils"))]
pub(crate) fn capped_parse_count() -> usize {
    CAPPED_PARSE_COUNT.with(std::cell::Cell::get)
}

/// Collapse an HTML error page to a short byte-count marker. Returns
/// `Some` only when the (trimmed) body opens like markup -- a misconfigured
/// base_url landing on a CDN / marketing 404 page -- so multi-KB markup
/// never lands in an error envelope or a log field. The byte count reflects
/// the ORIGINAL (untrimmed) body. Shared by the char-cap and byte-cap
/// sanitizers so both collapse HTML identically.
fn html_error_marker(body: &str) -> Option<String> {
    let trimmed = body.trim();
    let looks_like_html =
        trimmed.starts_with('<') || trimmed.to_ascii_lowercase().contains("<!doctype");
    looks_like_html.then(|| format!("<html error page, {} bytes>", body.len()))
}

/// Largest char-boundary index `<= cap` in `s`. Walks back from `cap` (or
/// the string end, whichever is smaller) to the previous UTF-8 char
/// boundary so a BYTE-count truncation never splits a multi-byte sequence.
/// Hand-rolled because `str::floor_char_boundary` is still unstable.
fn floor_char_boundary(s: &str, cap: usize) -> usize {
    let mut end = cap.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

/// Variant of [`sanitize_upstream_body`] that takes an explicit
/// CHARACTER cap. Used by [`debug_upstream_error_body`] for the 4 KB
/// debug-level full-body log so a JSON validation error with field
/// detail isn't truncated by the 512-char excerpt cap.
///
/// The cap counts CHARS, not bytes: this is a display / log excerpt where
/// char-count is the intended unit (the 512-char excerpt reads the same
/// whether or not the content is multi-byte). A caller that needs a hard
/// BYTE ceiling (e.g. a body re-parsed downstream, bounded by
/// [`crate::MAX_ERROR_BODY_BYTES`]) must use
/// [`sanitize_upstream_body_with_byte_cap`] instead -- char-count
/// truncation of multi-byte input can emit up to `4 * cap` bytes.
///
/// A body at or under `cap` bytes is returned trimmed and otherwise as it
/// was. A longer one is bounded at [`crate::MAX_ERROR_BODY_BYTES`] (stepping
/// back, when that bound cuts it, to the last byte no scrub rule takes, so a
/// token the bound splits is dropped), run through
/// [`crate::scrub_upstream_text`], and only then cut to `cap` chars: the
/// scrub must see the text before the cut, or a credential the cut splits
/// survives as an unrecognizable fragment. The `... [truncated]` marker is
/// appended even when the scrub alone brought the text under `cap`, so an
/// over-cap excerpt never parses as JSON.
pub fn sanitize_upstream_body_with_cap(body: &str, cap: usize) -> String {
    if let Some(marker) = html_error_marker(body) {
        return marker;
    }
    let trimmed = body.trim();
    if trimmed.len() <= cap {
        return trimmed.to_string();
    }
    scrubbed_cut(trimmed, cap)
}

/// Log-field excerpt of upstream-authored `text`: bounded and scrubbed
/// before it is control-filtered, so the scrub sees every blank a rule needs
/// and every credential whole. When neither `text` nor its scrub runs past
/// 256 characters, the result is [`crate::upstream_text_for_log`] of `text`.
/// Otherwise the scrubbed text is cut to 256 characters, marked
/// `... [truncated]`, then control-filtered. A text that ran past 256 before
/// the scrub is cut even when the scrub shortened it, and one the scrub grew
/// past 256 is cut too, so a cut excerpt always ends in the marker and never
/// parses as JSON. A `text` that already ends in the marker (an excerpt
/// another cut produced) is scrubbed with its dots and without the rest of
/// it, the marker is completed after, and that one marker is kept when the
/// result fits in 256 characters.
pub fn upstream_excerpt_for_log(text: &str) -> String {
    let ran_past = text.chars().count() > MAX;
    let scrubbed = scrub_marked_excerpt(bound_for_scrub(text));
    let fits = scrubbed.chars().count() <= MAX;
    if fits && (!ran_past || scrubbed.ends_with(TRUNCATION_MARKER)) {
        return sanitize_for_log(&scrubbed);
    }
    let excerpt = marked_cut(&scrubbed, MAX);
    sanitize_capped(&excerpt, excerpt.len())
}

/// The over-cap excerpt [`sanitize_upstream_body_with_cap`] cuts: `text`,
/// already judged to run past `cap` before any scrub, bounded
/// ([`bound_for_scrub`]), scrubbed, cut to `cap` chars, and always marked.
fn scrubbed_cut(text: &str, cap: usize) -> String {
    marked_cut(&crate::scrub_upstream_text(bound_for_scrub(text)), cap)
}

/// The first `cap` chars of already-scrubbed `text`, then the
/// `... [truncated]` marker.
fn marked_cut(text: &str, cap: usize) -> String {
    let mut s = text.chars().take(cap).collect::<String>();
    s.push_str(TRUNCATION_MARKER);
    s
}

/// The marker every cut excerpt ends in.
const TRUNCATION_MARKER: &str = "... [truncated]";

/// The tail of [`TRUNCATION_MARKER`] after its dots.
const TRUNCATION_TAG: &str = " [truncated]";

/// [`crate::scrub_upstream_text`] of `text` with the ` [truncated]` of one
/// trailing `... [truncated]` set aside. The scrub reads the text through
/// the marker's dots, so a token the cut left short still counts them as
/// it does in the plain scrub, and the tag is put back after; when the
/// scrub took the dots into a redaction they are put back too. A value the
/// cut left open is redacted up to the marker, and the result ends in
/// exactly one marker.
pub(crate) fn scrub_marked_excerpt(text: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    let Some(head) = text.strip_suffix(TRUNCATION_TAG) else {
        return crate::scrub_upstream_text(text);
    };
    if !head.ends_with("...") {
        return crate::scrub_upstream_text(text);
    }
    match crate::scrub_upstream_text(head) {
        Cow::Borrowed(_) => Cow::Borrowed(text),
        Cow::Owned(mut scrubbed) => {
            let tail = if scrubbed.ends_with("...") {
                TRUNCATION_TAG
            } else {
                TRUNCATION_MARKER
            };
            scrubbed.push_str(tail);
            Cow::Owned(scrubbed)
        }
    }
}

/// `text` bounded at [`crate::MAX_ERROR_BODY_BYTES`] bytes, stepping back
/// to the last byte that ends every scrub span, so the scrub never sees
/// part of a token the bound split. The result is valid UTF-8 and at most
/// that many bytes.
#[must_use]
pub fn bound_for_scrub(text: &str) -> &str {
    bound_for_scrub_at(text, crate::MAX_ERROR_BODY_BYTES)
}

/// `text` bounded at `limit` bytes. When the bound cuts it, the cut steps
/// back to the last byte that ends every scrub span
/// ([`crate::upstream_scrub::ends_every_span`]), an ASCII byte, so the cut
/// lands on a char boundary and the scrub never sees part of a token the
/// bound split; with no such byte the whole bounded text is dropped.
fn bound_for_scrub_at(text: &str, limit: usize) -> &str {
    let bytes = text.as_bytes();
    if bytes.len() <= limit {
        return text;
    }
    let end = bytes[..=limit]
        .iter()
        .rposition(|&b| crate::upstream_scrub::ends_every_span(b))
        .unwrap_or(0);
    &text[..end]
}

/// Variant of [`sanitize_upstream_body_with_cap`] whose `cap` is a hard
/// TOTAL BYTE ceiling: the ENTIRE returned string (excerpt plus any
/// truncation marker) never exceeds `cap` bytes, and the cut steps back to
/// the last byte no scrub span takes (as [`bound_for_scrub`] does), so it lands
/// on a UTF-8 char boundary and never inside a token a later scrub of the
/// carried text would redact whole. The text is not scrubbed here. Unlike
/// the char-cap sibling, `4 * cap`-byte blowups on all-multi-byte input
/// cannot happen -- so this is the variant used where the resulting body is
/// bounded by a byte ceiling and re-parsed downstream (the request-fault
/// envelope carried at [`crate::MAX_ERROR_BODY_BYTES`]). Callers relying on
/// a strict transport / storage budget get exactly `cap` bytes at most
/// (assuming `cap >= "... [truncated]".len()`; smaller caps are degenerate
/// and unused here).
pub fn sanitize_upstream_body_with_byte_cap(body: &str, cap: usize) -> String {
    if let Some(marker) = html_error_marker(body) {
        return marker;
    }
    let trimmed = body.trim();
    if trimmed.len() <= cap {
        return trimmed.to_string();
    }
    const MARKER: &str = "... [truncated]";
    // Reserve room for the marker so excerpt + marker together stay within
    // `cap`, not `cap + MARKER.len()`.
    let budget = cap.saturating_sub(MARKER.len());
    format!("{}{MARKER}", bound_for_scrub_at(trimmed, budget))
}

/// Cap on the full upstream error body emitted at `tracing::debug!`.
/// 4 KB is large enough to fit any field-level JSON validation error
/// Bedrock / Anthropic / OpenAI returns in practice, while still
/// bounded so a malicious or compromised upstream can't drive log
/// volume by returning megabyte-sized error pages.
pub(crate) const MAX_DEBUG_BODY_BYTES: usize = 4096;

/// Default cap on the serialized body emitted at TRACE level by all
/// four body trace helpers (`trace_ingress_body`,
/// `trace_outgoing_body`, `trace_upstream_success_body`,
/// `trace_egress_body`). 16 KB is generous for diagnosis without
/// flooding logs when a debug session gets left on by accident.
///
/// Operators capturing live-traffic fixtures need full bodies, not
/// truncated ones, because real claude-code requests routinely
/// exceed 16 KB (full conversation history + tool defs +
/// cache_control breakpoints). Set `ROUTECTL_TRACE_BODY_BYTES=<n>`
/// to override at process start; a 1 MB value (`1048576`) covers
/// almost all real bodies. See [`trace_body_cap`] for the resolution
/// rule. The const name is kept for downstream consumers that read
/// the default at compile time.
pub const MAX_TRACE_BODY_BYTES: usize = 16 * 1024;

/// Truncate a JSON value to its compact-stringified form, capped at `cap`
/// bytes with a `... [truncated at <cap> bytes]` tail. Used by the four
/// body-trace helpers.
///
/// `serde_json::to_string` preserves non-ASCII codepoints as multi-byte
/// UTF-8 (it does NOT escape them as `\uXXXX`), so a naive `&s[..cap]`
/// slice can land in the middle of a UTF-8 sequence and panic. This
/// helper walks back to the previous char boundary before slicing.
fn truncate_json_for_log(body: &serde_json::Value, cap: usize) -> String {
    cut_for_log(serde_json::to_string(body).unwrap_or_default(), cap)
}

fn cut_for_log(text: String, cap: usize) -> String {
    if text.len() > cap {
        let end = floor_char_boundary(&text, cap);
        format!("{}... [truncated at {cap} bytes]", &text[..end])
    } else {
        text
    }
}

/// Resolved trace body cap. Reads `ROUTECTL_TRACE_BODY_BYTES` once
/// from the env on first use and freezes the value via `OnceLock`.
/// Resolution order: env value (when set, numeric, and `> 0`); else
/// [`MAX_TRACE_BODY_BYTES`] (16 KB).
///
/// Same setup caveat as `redact_enabled`: set the env var BEFORE
/// launching routectl. The resolved value is announced once at
/// startup via [`log_trace_body_cap_status`] so operators can confirm
/// the override took effect.
pub fn trace_body_cap() -> usize {
    static CAP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| resolve_trace_body_bytes(process_env).value)
}

/// Read the cap env var and emit a single `info` line so operators
/// can confirm the resolved value at startup. Calling this also
/// seeds the `OnceLock` with the value present at process boot.
/// Mirror of [`log_redaction_status`].
pub fn log_trace_body_cap_status() {
    static EMITTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    let cap = trace_body_cap();
    EMITTED.get_or_init(|| {
        tracing::info!(
            trace_body_cap = cap,
            default = MAX_TRACE_BODY_BYTES,
            "ROUTECTL_TRACE_BODY_BYTES resolved (frozen for the rest of this process)"
        );
    });
}

/// Parse a boolean-ish env var value: trim surrounding whitespace,
/// ASCII-lowercase, then match the accepted truthy spellings
/// (`1`/`true`/`yes`/`on`). Anything else (including empty) is false.
/// Shared by [`redact_enabled`] and [`header_trace_enabled`] so the two
/// toggles agree on spelling -- both are case-insensitive and both
/// accept `on`.
fn parse_bool_env(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Whether `ROUTECTL_LOG_REDACT_PROMPTS` is set to a truthy value.
///
/// Read once on the FIRST CALL that fires (i.e., the first time TRACE
/// is enabled and a `trace_*_body` helper actually runs). The
/// `OnceLock` then freezes the resolved value. Setting the env var
/// before the first traced body is sufficient; flipping it afterward
/// has no effect.
///
/// When the env var is unset, the value is the hardcoded default
/// (false).
///
/// Practical implication: operators MUST set
/// `ROUTECTL_LOG_REDACT_PROMPTS=1` BEFORE launching routectl (or
/// before flipping TRACE for the first time). The cached-false case
/// (env var set after the first call) silently disables redaction
/// even though the operator believes they enabled it. There is a
/// matching `info`-level startup line in [`log_redaction_status`], so
/// operators can confirm the resolved value once at server boot.
pub(crate) fn redact_enabled() -> bool {
    static REDACT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *REDACT.get_or_init(|| resolve_redact_prompts(process_env).value)
}

/// Whether prompt redaction is on for this process, for callers OUTSIDE the
/// traced-body path that must still honor the operator's opt-in.
///
/// A log field carrying a caller-chosen free-text value (an unrecognized
/// protocol tag, say) is not reachable by [`redact_prompts_in`] -- it never
/// passes through a traced body -- yet an operator who set the knob has
/// asked for exactly that class of content to stay out of the logs. Such a
/// site reads this flag and renders a fixed placeholder instead.
///
/// Resolution and freezing are `redact_enabled`'s, so every surface in
/// the process agrees on one value for the whole run.
#[must_use]
pub fn redact_prompts_enabled() -> bool {
    redact_enabled()
}

/// Whether `ROUTECTL_TRACE_HEADERS` is set to a truthy value
/// (`1`/`true`/`yes`, case-insensitive, trimmed; default false).
///
/// Read once on the FIRST CALL via `OnceLock` and frozen for the rest
/// of the process. When env is unset, the value is the hardcoded
/// default (false). Same setup caveat as `redact_enabled`: set the env
/// var BEFORE launching routectl; flipping it afterward has no effect.
/// Default false makes the four `trace_*_headers` helpers a no-op
/// unless the operator opts in -- header lines carry auth and other
/// verbatim values and must not flow into logs by accident. The
/// matching startup `info` line is emitted by
/// [`log_header_trace_status`].
pub fn header_trace_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| resolve_trace_headers(process_env).value)
}

/// Env var that decides [`header_trace_enabled`] when set.
pub const TRACE_HEADERS_ENV: &str = "ROUTECTL_TRACE_HEADERS";
/// Env var that decides [`redact_prompts_enabled`] when set.
pub const REDACT_PROMPTS_ENV: &str = "ROUTECTL_LOG_REDACT_PROMPTS";
/// Env var that decides [`trace_body_cap`] when set to a positive integer.
pub const TRACE_BODY_BYTES_ENV: &str = "ROUTECTL_TRACE_BODY_BYTES";
/// [`header_trace_enabled`] when [`TRACE_HEADERS_ENV`] is unset.
pub const DEFAULT_TRACE_HEADERS: bool = false;
/// [`redact_prompts_enabled`] when [`REDACT_PROMPTS_ENV`] is unset.
pub const DEFAULT_REDACT_PROMPTS: bool = false;

/// Where a resolved log knob's value came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogKnobSource {
    /// The named environment variable decided it.
    Env(&'static str),
    /// Nothing set it; the value is the code default.
    Default,
}

/// A log knob's value with the layer that supplied it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogKnob<T> {
    /// The value the knob resolves to.
    pub value: T,
    /// The layer that supplied [`Self::value`].
    pub source: LogKnobSource,
}

/// The process environment reader the log knob readers resolve with.
#[must_use]
pub fn process_env(var: &str) -> Option<String> {
    std::env::var(var).ok()
}

/// Resolve the header-trace knob: [`TRACE_HEADERS_ENV`] when set (any
/// value; only the truthy spellings read true), else
/// [`DEFAULT_TRACE_HEADERS`]. `env` looks up an environment variable;
/// [`header_trace_enabled`] passes [`process_env`].
pub fn resolve_trace_headers(env: impl Fn(&str) -> Option<String>) -> LogKnob<bool> {
    resolve_bool_knob(&env, TRACE_HEADERS_ENV, DEFAULT_TRACE_HEADERS)
}

/// Resolve the prompt-redaction knob the way [`resolve_trace_headers`]
/// resolves its knob, over [`REDACT_PROMPTS_ENV`] and
/// [`DEFAULT_REDACT_PROMPTS`].
pub fn resolve_redact_prompts(env: impl Fn(&str) -> Option<String>) -> LogKnob<bool> {
    resolve_bool_knob(&env, REDACT_PROMPTS_ENV, DEFAULT_REDACT_PROMPTS)
}

/// Resolve the trace body cap: [`TRACE_BODY_BYTES_ENV`] when it parses
/// to a positive integer, else [`MAX_TRACE_BODY_BYTES`]. A zero or
/// unparseable value falls through to the default.
pub fn resolve_trace_body_bytes(env: impl Fn(&str) -> Option<String>) -> LogKnob<usize> {
    match env(TRACE_BODY_BYTES_ENV)
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
    {
        Some(n) => LogKnob {
            value: n,
            source: LogKnobSource::Env(TRACE_BODY_BYTES_ENV),
        },
        None => LogKnob {
            value: MAX_TRACE_BODY_BYTES,
            source: LogKnobSource::Default,
        },
    }
}

fn resolve_bool_knob(
    env: &impl Fn(&str) -> Option<String>,
    var: &'static str,
    default: bool,
) -> LogKnob<bool> {
    match env(var) {
        Some(v) => LogKnob {
            value: parse_bool_env(&v),
            source: LogKnobSource::Env(var),
        },
        None => LogKnob {
            value: default,
            source: LogKnobSource::Default,
        },
    }
}

/// Read the redaction env var and emit a single `info` line so
/// operators can confirm the resolved value at startup. Calling this
/// also seeds the `OnceLock` with the value present at process boot,
/// which is the value the rest of the run will see -- making the
/// "set the env var before launching" requirement observable. Safe
/// to call multiple times: the underlying value is frozen by
/// [`redact_prompts_enabled`] and the `info` line emits at most once
/// per process.
pub fn log_redaction_status() {
    static EMITTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    let enabled = redact_enabled();
    EMITTED.get_or_init(|| {
        tracing::info!(
            redact_prompts = enabled,
            "ROUTECTL_LOG_REDACT_PROMPTS resolved (frozen for the rest of this process)"
        );
    });
}

/// Read the header-trace env var and emit a single `info` line so
/// operators can confirm the resolved value at startup. Seeds the
/// `OnceLock` with the boot-time value, making the "set the env var
/// before launching" requirement observable. Mirror of
/// [`log_redaction_status`] and [`log_trace_body_cap_status`].
pub fn log_header_trace_status() {
    static EMITTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    let enabled = header_trace_enabled();
    EMITTED.get_or_init(|| {
        tracing::info!(
            trace_headers = enabled,
            "ROUTECTL_TRACE_HEADERS resolved (frozen for the rest of this process)"
        );
    });
}

/// Public facade for the body-trace helpers.
///
/// Reasoning-replay carry artifacts (`encrypted_content`, a
/// `type:"thinking"` block's `signature`, a `type:"redacted_thinking"`
/// block's `data`, and a `type:"reasoning"` item's `id`) are ALWAYS
/// redacted, independent of `ROUTECTL_LOG_REDACT_PROMPTS` -- they are
/// opaque cryptographic blobs and upstream item ids that must never
/// reach a trace body at any level (a security constraint, not a
/// prompt-privacy preference). The value of any credential-named key
/// (`authorization_token`, `authorization`, `api_key`, `*_token`, ...)
/// is likewise ALWAYS redacted at any depth, and so is the encoded request a
/// Bedrock token count carries (`invokeModel.body`).
///
/// When `ROUTECTL_LOG_REDACT_PROMPTS=1` is additionally set, the full
/// walk also replaces known user-content fields with `<redacted len=N>`
/// placeholders while preserving structural fields (model, tools,
/// sampling params, finish_reason, usage). When the env var is unset,
/// only the reasoning-artifact and credential-key redaction runs and
/// every other field is returned unchanged.
///
/// Best-effort redaction: covers the wire shapes used by OpenAI Chat
/// Completions, Anthropic Messages, and OpenAI Responses (request
/// and response bodies on each). An unknown wire field carrying user
/// data could still leak. Document the trade-off when surfacing this
/// knob to operators.
pub fn redact_prompts_in(body: &serde_json::Value) -> serde_json::Value {
    redact_prompts_with_flag(body, redact_enabled())
}

/// Test-friendly variant of [`redact_prompts_in`] that takes the flag
/// explicitly, sidestepping the process-global `OnceLock` so unit
/// tests can pin both branches deterministically.
///
/// `enabled` governs ONLY prompt/content-text redaction. Reasoning
/// artifacts and credential-named keys are redacted in both branches:
/// the full [`redact_value`] walk covers them (it calls
/// [`redact_reasoning_artifact_fields`] and [`redact_credential_fields`]
/// per object), and the flag-off branch runs the same two helpers via
/// [`redact_reasoning_artifacts`]. Only the returned clone is modified.
pub(crate) fn redact_prompts_with_flag(
    body: &serde_json::Value,
    enabled: bool,
) -> serde_json::Value {
    let mut v = body.clone();
    redact_in_place(&mut v, enabled);
    v
}

/// In-place form of [`redact_prompts_with_flag`], for callers that already
/// own a parsed value they will not reuse unredacted. A body that is one bare
/// string has no key to judge it by and is redacted whole.
pub(crate) fn redact_in_place(v: &mut serde_json::Value, enabled: bool) {
    if enabled {
        if let serde_json::Value::String(text) = v {
            *v = serde_json::Value::String(redacted_text(text));
            return;
        }
        redact_top_level_string_input(v);
        redact_value(v, Place::Body);
    } else {
        redact_reasoning_artifacts(v);
    }
}

/// A Responses request's `input` may be the prompt as one bare string. Only
/// the top level is matched: nested `input` keys are tool payloads with
/// their own type-gated rules, and an item array keeps walking.
fn redact_top_level_string_input(v: &mut serde_json::Value) {
    if let Some(input) = v.get_mut("input")
        && input.is_string()
    {
        redact_string_or_recurse(input);
    }
}

/// Walk `v` and redact reasoning-replay carry artifacts and
/// credential-named keys wherever they appear, leaving every other field
/// untouched. Applied UNCONDITIONALLY by the body-trace helpers when the
/// prompt-redaction knob is off, so a reasoning blob, its `data` /
/// `signature` sibling, an upstream reasoning item id, or a connector
/// credential can never reach a trace body at any level.
fn redact_reasoning_artifacts(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Array(arr) => {
            for elem in arr {
                redact_reasoning_artifacts(elem);
            }
        }
        serde_json::Value::Object(map) => {
            redact_reasoning_artifact_fields(map);
            redact_credential_fields(map);
            redact_encoded_request(map);
            for (_, child) in map.iter_mut() {
                redact_reasoning_artifacts(child);
            }
        }
        _ => {}
    }
}

/// True if a lowercased body key names a credential-valued field. Fails
/// closed: any key containing `authorization`, `authentication`,
/// `api_key`, `api-key`, `apikey`, `private_key`, `private-key`,
/// `privatekey`, `secret`, `password`, or
/// `bearer`, or ending in `token` but not `tokens` (`access_token`,
/// `refresh-token`, `accessToken` lowercased), matches.
///
/// Deliberately narrower than [`header_name_looks_credential`]: a bare
/// `token` substring would swallow `max_tokens`, `budget_tokens`,
/// `max_output_tokens`, usage counts like `input_tokens`, and Gemini's
/// `promptTokenCount`, which are the structural fields a body trace exists
/// to show.
pub(crate) fn body_key_looks_credential(lc: &str) -> bool {
    lc.contains("authorization")
        || lc.contains("authentication")
        || lc.contains("api_key")
        || lc.contains("api-key")
        || lc.contains("apikey")
        || lc.contains("private_key")
        || lc.contains("private-key")
        || lc.contains("privatekey")
        || lc.contains("secret")
        || lc.contains("password")
        || lc.contains("bearer")
        || (lc.ends_with("token") && !lc.ends_with("tokens"))
}

/// Redact the value of every credential-named key on a single object map,
/// in place, independent of `ROUTECTL_LOG_REDACT_PROMPTS`. Covers
/// connector shapes such as `mcp_servers[].authorization_token` and a
/// Responses MCP tool's `authorization`. A `headers` object holds HTTP
/// header names, so its children are judged by the header-trace rule
/// ([`is_redact_header`]) instead, which also catches `Cookie` and
/// `*-Key` names the body-key rule would pass.
///
/// Key-based only: a credential embedded in a URL query string (for
/// example inside `server_url`) or inside the value of a non-credential
/// key is not detected.
fn redact_credential_fields(map: &mut serde_json::Map<String, serde_json::Value>) {
    for (key, entry) in map.iter_mut() {
        let lc = key.to_ascii_lowercase();
        if body_key_looks_credential(&lc) {
            redact_whole_value(entry);
        } else if lc == "headers"
            && let serde_json::Value::Object(headers) = entry
        {
            for (name, value) in headers.iter_mut() {
                if is_redact_header(name) {
                    redact_whole_value(value);
                }
            }
        }
    }
}

/// The request a Bedrock token count carries as base64 under
/// `invokeModel.body`. No rule can judge the keys inside it, so it shows only
/// its length, independent of `ROUTECTL_LOG_REDACT_PROMPTS`. A value of any
/// other form there collapses whole.
fn redact_encoded_request(map: &mut serde_json::Map<String, serde_json::Value>) {
    if let Some(body) = map
        .get_mut("invokeModel")
        .and_then(|invoke| invoke.get_mut("body"))
    {
        redact_whole_value(body);
    }
}

/// Whether `v` holds, at any depth, a member whose value a body trace always
/// hides because of its name, whatever that value is.
pub fn holds_credential_key(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Array(elems) => elems.iter().any(holds_credential_key),
        serde_json::Value::Object(map) => map.iter().any(|(key, entry)| {
            let lc = key.to_ascii_lowercase();
            body_key_looks_credential(&lc)
                || (lc == "headers"
                    && entry
                        .as_object()
                        .is_some_and(|headers| headers.keys().any(|name| is_redact_header(name))))
                || holds_credential_key(entry)
        }),
        _ => false,
    }
}

/// A string becomes `<redacted len=N>`; any other value collapses whole, so
/// a structured one never exposes its inner fields.
fn redact_whole_value(entry: &mut serde_json::Value) {
    *entry = match entry {
        serde_json::Value::String(s) => serde_json::Value::String(redacted_text(s)),
        _ => redacted_object(),
    };
}

/// Redact the reasoning-replay carry artifacts on a single object map,
/// in place. These are opaque cryptographic carry blobs and upstream
/// item identifiers -- never operator-facing triage metadata -- so a
/// body-tracing path must never surface them, REGARDLESS of the
/// `ROUTECTL_LOG_REDACT_PROMPTS` prompt-redaction knob:
///
/// - `encrypted_content` (OpenAI Responses reasoning item carry blob),
/// - a `type:"thinking"` block's `signature` (Anthropic reasoning carry
///   blob; a Bedrock `reasoningText.signature` -- no `type:"thinking"`
///   sibling -- is an operator triage signal and stays visible),
/// - a `type:"redacted_thinking"` block's `data` (opaque safety blob),
/// - a `type:"reasoning"` item's `id` (the upstream reasoning item id;
///   other item ids -- message, tool_call, response -- stay visible for
///   triage).
///
/// Shared by [`redact_reasoning_artifacts`] (knob-off walk) and
/// [`redact_value`] (full-redaction walk) so the reasoning rules live in
/// one place.
fn redact_reasoning_artifact_fields(map: &mut serde_json::Map<String, serde_json::Value>) {
    let type_str = map.get("type").and_then(serde_json::Value::as_str);
    let is_thinking = type_str == Some("thinking");
    let is_redacted_thinking = type_str == Some("redacted_thinking");
    let is_reasoning = type_str == Some("reasoning");
    if let Some(entry) = map.get_mut("encrypted_content") {
        redact_string_or_recurse(entry);
    }
    if is_thinking && let Some(sig) = map.get_mut("signature") {
        redact_string_or_recurse(sig);
    } else if is_redacted_thinking && let Some(data) = map.get_mut("data") {
        redact_string_or_recurse(data);
    } else if is_reasoning && let Some(id) = map.get_mut("id") {
        redact_string_or_recurse(id);
    }
}

/// Where a value stands on the way from the root of a body to the JSON
/// schemas in it. Only a schema at a place where one of the formats holds one
/// may name a property like a hidden member and stay readable.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    /// A request, a reply, or an object that wraps one or a part of its
    /// settings.
    Body,
    /// The input or output items of a Responses body, or the one of an event.
    Items,
    /// The turns of a `messages` list.
    Turns,
    /// The content blocks of a system turn.
    SystemBlocks,
    /// A tool, a list of them, or the object that holds a tool's function.
    Tool,
    /// The function declarations of a Gemini tool.
    Declarations,
    /// A Converse `toolSpec`.
    ToolSpec,
    /// The `inputSchema` of a Converse `toolSpec`, a wrapper of the schema.
    ToolSpecSchema,
    /// The settings of a structured answer.
    Format,
    /// A JSON schema or a list of them.
    Schema,
    /// A map from names the client chose to JSON schemas.
    SchemaNames,
    /// Anything else. No schema stands below.
    Data,
}

impl Place {
    /// Whether `map`, an object in this place, is of the kind that leads to
    /// tools: a Responses item that lists them, a system turn, or its block
    /// that adds them.
    fn leads_to_tools(self, map: &serde_json::Map<String, serde_json::Value>) -> bool {
        let label = |key: &str| map.get(key).and_then(serde_json::Value::as_str);
        match self {
            Self::Items => matches!(
                label("type"),
                Some("additional_tools" | "mcp_list_tools" | "tool_search_output")
            ),
            Self::Turns => label("role") == Some("system"),
            Self::SystemBlocks => label("type") == Some("tool_addition"),
            _ => false,
        }
    }

    /// The place of `entry`, the member `key` of an object in this place.
    /// `leads_to_tools` is what [`Self::leads_to_tools`] says of the object.
    fn member(self, key: &str, entry: &serde_json::Value, leads_to_tools: bool) -> Self {
        match (self, key) {
            (Self::Body, "tools" | "functions") => Self::Tool,
            (Self::Body, "input" | "output") if entry.is_array() => Self::Items,
            (
                Self::Body,
                "input"
                | "converse"
                | "request"
                | "response"
                | "toolConfig"
                | "additionalModelRequestFields",
            ) => Self::Body,
            (
                Self::Body,
                "response_format" | "text" | "output_config" | "output_format" | "generationConfig",
            )
            | (Self::Format, "format" | "json_schema") => Self::Format,
            (Self::Body, "item") => Self::Items,
            (Self::Body, "messages") => Self::Turns,
            (Self::Turns, "content") if leads_to_tools => Self::SystemBlocks,
            (Self::Items | Self::SystemBlocks, "tools") if leads_to_tools => Self::Tool,
            (Self::Tool, "tools" | "function") => Self::Tool,
            (Self::Tool, "functionDeclarations") => Self::Declarations,
            (Self::Tool, "toolSpec") => Self::ToolSpec,
            (Self::ToolSpec, "inputSchema") => Self::ToolSpecSchema,
            (
                Self::Tool,
                "input_schema" | "inputSchema" | "output_schema" | "outputSchema" | "parameters",
            )
            | (
                Self::Declarations,
                "parameters" | "parametersJsonSchema" | "response" | "responseJsonSchema",
            )
            | (Self::ToolSpecSchema, "json")
            | (Self::Format, "schema" | "responseSchema" | "responseJsonSchema")
            | (Self::SchemaNames, _) => Self::Schema,
            (Self::Schema, keyword) => match keyword_scope(keyword) {
                KeyScope::Schema => Self::Schema,
                KeyScope::SchemaNames => Self::SchemaNames,
                _ => Self::Data,
            },
            _ => Self::Data,
        }
    }

    /// The place of an element of an array in this place.
    const fn element(self) -> Self {
        match self {
            Self::Items
            | Self::Turns
            | Self::SystemBlocks
            | Self::Tool
            | Self::Declarations
            | Self::Schema => self,
            _ => Self::Data,
        }
    }
}

/// Recursive in-place redaction. Key-aware: only known user-content
/// keys are replaced; structural keys (model, tools, finish_reason,
/// usage, role, ...) recurse unchanged. The rules for one kind of block or
/// item ([`redact_block_fields`]) run before the per-key sweep. `place` is
/// where `v` stands.
fn redact_value(v: &mut serde_json::Value, place: Place) {
    match v {
        serde_json::Value::Array(arr) => {
            for elem in arr {
                redact_value(elem, place.element());
            }
        }
        serde_json::Value::Object(map) => {
            // Reasoning-replay carry artifacts (encrypted_content,
            // thinking signature, redacted_thinking data, reasoning
            // item id) are redacted here as well as on the knob-off
            // path, so full redaction is a superset of the unconditional
            // reasoning redaction. Rules live in one shared helper.
            redact_reasoning_artifact_fields(map);
            redact_credential_fields(map);
            redact_encoded_request(map);
            redact_named_members(map, place);
            // Whole-object replacements first.
            //
            redact_blocks(map, place);
            redact_gemini_tool_payloads(map);
            // `toolResult.content[*].json` is a value returned from a tool
            // that may carry user-derived data.
            if let Some(tool_result) = map.get_mut("toolResult")
                && let Some(obj) = tool_result.as_object_mut()
                && let Some(content) = obj.get_mut("content")
                && let Some(arr) = content.as_array_mut()
            {
                for part in arr {
                    if let Some(part_obj) = part.as_object_mut() {
                        // `json` is opaque structured data
                        // returned by a tool; collapse it
                        // wholesale rather than walking it
                        // (no known content-bearing leaf
                        // shape beneath this key). The
                        // sibling `text` key is handled by
                        // the generic per-key sweep below
                        // when recursion reaches the part
                        // object via the `_` arm.
                        if let Some(json_val) = part_obj.get_mut("json") {
                            *json_val = redacted_object();
                        }
                    }
                }
            }
            // Bedrock Converse `reasoningContent` block: the
            // `reasoningText.text` leaf is caught by the generic
            // `text`-key sweep on recursion. But Converse also carries
            // a `redactedContent` variant whose value is an opaque
            // safety-redacted-by-AWS payload (encrypted bytes, often
            // base64). It is NOT user-supplied prompt content per se,
            // but it IS derived from the prompt and must not flow
            // verbatim into a routectl trace log. Replace wholesale.
            if let Some(reasoning) = map.get_mut("reasoningContent")
                && let Some(obj) = reasoning.as_object_mut()
                && let Some(rc) = obj.get_mut("redactedContent")
            {
                *rc = redacted_object();
            }
            // Bedrock Converse `promptVariables`: a bag of named
            // template variables substituted into a prompt template.
            // Values are user-derived strings/objects. Defensive
            // coverage -- the field isn't currently emitted by
            // routectl's Converse adapter, but operators can pass it
            // through `additionalModelRequestFields`. Replace the
            // whole bag with an opaque marker so a future surface
            // doesn't leak.
            if let Some(pv) = map.get_mut("promptVariables") {
                *pv = redacted_object();
            }
            // OpenAI Responses `prompt.variables`: the same kind of
            // template-variable bag, keys and values both caller-written.
            if let Some(variables) = map
                .get_mut("prompt")
                .and_then(|p| p.as_object_mut())
                .and_then(|p| p.get_mut("variables"))
            {
                *variables = redacted_object();
            }
            // Anthropic `citations`: an array (or object) of citation
            // entries carrying `cited_text` + `document_title` echoed
            // from the source document -- user-derived content. Collapse
            // the whole value wholesale (precedent: promptVariables);
            // this covers cited_text AND document_title in one move
            // without per-leaf arms. Keyed off the `citations` key, so
            // the structural `type:"text"` sibling on a citation-bearing
            // block still redacts via the per-key sweep.
            if let Some(citations) = map.get_mut("citations") {
                *citations = redacted_object();
            }
            // OpenAI Responses `annotations`: an array on an
            // `output_text` block carrying url_citation entries with a
            // `title`, a free (non-`data:`) source `url`, and quoted
            // source `text` echoed from the cited document -- all
            // user-derived content. None of these redact under the
            // per-key sweep: `title` has no arm, the source `url` is a
            // plain `https://...` (so the data-URI-only `url` arm skips
            // it), and the quoted `text` would redact but the title/url
            // would still leak. Collapse the whole value wholesale
            // (precedent: citations); the sibling structural
            // `type:"output_text"` and the block-level `text` stay
            // visible / redact via their own arms because this is keyed
            // off the `annotations` key, not the parent `type`.
            //
            // Audited-and-already-covered sibling leaves (no new code):
            // Anthropic citations' `cited_text` + `document_title` (the
            // `citations` arm above), OpenAI Responses
            // `summary[*].text` (the `text` arm), and tool-result string
            // content (the `output` / `content` arms).
            if let Some(annotations) = map.get_mut("annotations") {
                *annotations = redacted_object();
            }
            // Anthropic/OpenAI Responses `metadata` and OpenAI Responses
            // `client_metadata`: caller-supplied free-form key/value bags,
            // both preserved verbatim end-to-end (ingress parse -> egress
            // wire) precisely because the arm list below cannot enumerate
            // arbitrary keys. A client sending an unlisted key (e.g.
            // `metadata.user_email`) would otherwise flow that value raw
            // into a TRACE body. Collapse the whole object wholesale
            // (precedent: promptVariables/citations/annotations above).
            // The `user_id` / `session_id` / `prompt_cache_key` / `user`
            // arms in the per-key sweep below still serve a reachable path
            // for `prompt_cache_key` and `user` -- both TOP-LEVEL fields,
            // never nested under `metadata`; the `metadata.user_id` /
            // `metadata.session_id` leaves they also named are now
            // redundant (covered by this whole-object collapse) but kept
            // for defense-in-depth in case a future caller flattens them
            // to the top level.
            if let Some(metadata) = map.get_mut("metadata") {
                *metadata = redacted_object();
            }
            if let Some(client_metadata) = map.get_mut("client_metadata") {
                *client_metadata = redacted_object();
            }
            // The pages a search-backed Chat model lists beside its reply. A
            // tool schema can name a property the same way and holds no list.
            if let Some(results) = map.get_mut("search_results")
                && lists_pages(results)
            {
                redact_page_text(results);
            }
            // Gemini's search queries, pages and quoted text. No member of
            // these is modeled here, so each goes whole. Read only on a reply's
            // candidates: a tool schema can name a property the same way.
            if let Some(candidates) = map.get_mut("candidates").and_then(|c| c.as_array_mut()) {
                for candidate in candidates.iter_mut().filter_map(|c| c.as_object_mut()) {
                    for key in GEMINI_PAGE_METADATA {
                        if let Some(metadata) = candidate.get_mut(key) {
                            *metadata = redacted_object();
                        }
                    }
                }
            }
            // Bedrock inline image / document source: the `source` object
            // carries the base64 payload under a `bytes` leaf
            // (`{"source":{"bytes":"<base64>"}}`). Redact that leaf at any
            // length and in any form that can hold text, but ONLY when it
            // sits under a `source` object -- a `bytes` field anywhere else
            // (e.g. a length counter) must stay visible, so this is
            // parent-gated rather than a blind any-key arm.
            if let Some(source) = map.get_mut("source").and_then(|s| s.as_object_mut())
                && let Some(bytes) = source.get_mut("bytes")
            {
                redact_text_value(bytes);
            }
            // An Anthropic plain-text document source carries the document
            // text itself under `data`, so no length threshold applies.
            if let Some(source) = map.get_mut("source").and_then(|s| s.as_object_mut())
                && source.get("type").and_then(serde_json::Value::as_str) == Some("text")
                && let Some(data) = source.get_mut("data")
            {
                redact_long_string_leaf(data, 0);
            }

            // Per-key sweep. Known user-content keys are redacted at
            // the leaf; everything else recurses. Reasoning-artifact
            // keys (encrypted_content, thinking signature,
            // redacted_thinking data, reasoning id) were already handled
            // above by `redact_reasoning_artifact_fields`.
            let keys: Vec<String> = map.keys().cloned().collect();
            let leads_to_tools = place.leads_to_tools(map);
            for k in keys {
                let Some(entry) = map.get_mut(&k) else {
                    continue;
                };
                let below = place.member(&k, entry, leads_to_tools);
                match k.as_str() {
                    // Always-redact text leaves across all wire shapes.
                    // Covers `{type:"text", text}`, `{type:"input_text",
                    // text}`, `{type:"output_text", text}`, Anthropic
                    // thinking text, OpenAI Responses `summary[*].text`
                    // (reasoning summary), function_call `arguments`,
                    // the OpenAI Responses `refusal` block where the
                    // safety reason echoes prompt-derived content, and an
                    // audio block's `transcript` (the spoken-content
                    // transcription is user content by nature), and the
                    // `stdout` / `stderr` of an Anthropic code-execution
                    // result, and Chat-lane `reasoning_content` (the model's
                    // reasoning on a message, response or history turn).
                    "text" | "thinking" | "instructions" | "reasoning" | "refusal"
                    | "transcript" | "stdout" | "stderr" | "reasoning_content" => {
                        redact_text_in(entry, below);
                    }
                    // A tool call's arguments: a JSON-encoded string, or an
                    // already-parsed object from an upstream that sends one.
                    "arguments" => redact_tool_payload(entry),
                    // `system` and `content` can be string OR array of
                    // parts. Redact at leaf when string; recurse when
                    // structured (covers Anthropic system blocks +
                    // OpenAI Chat Completions message-content arrays).
                    //
                    // `output` covers the OpenAI Responses
                    // `function_call_output.output` field on outgoing
                    // request items: it's either a flat tool-result
                    // string (leaf -- without this arm, the generic
                    // `_` fell into `redact_value` which is a no-op
                    // on Strings, and the tool-result content leaked
                    // verbatim into the trace log) or an array of
                    // typed parts whose inner `text` leaves are
                    // caught by the `text` arm on recursion. Also
                    // covers the Responses RESPONSE body's top-level
                    // `output: [...]` array and Bedrock Converse
                    // `output: {message: ...}` object -- both
                    // structured shapes recurse cleanly.
                    "system" | "content" | "output" => {
                        redact_text_in(entry, below);
                    }
                    // Image / document source data (base64). Only
                    // redact long strings to avoid eating short MIME
                    // type values; the 256-byte threshold (s.len(), not
                    // chars) is well below any real image payload but
                    // well above any MIME string. Base64 is ASCII so
                    // bytes == chars in practice. Recurse on non-string
                    // values (e.g. a structured `data` object).
                    "data" => {
                        if entry.is_string() {
                            redact_long_string_leaf(entry, 256);
                        } else {
                            redact_value(entry, below);
                        }
                    }
                    // Upload payload leaf, redacted wherever the key
                    // appears regardless of parent `type` or length. Two
                    // wire shapes carry it: the OpenAI Chat `file` block
                    // (`{type:"file", file:{file_data:"<base64>"}}`) and
                    // the provider-normalized OpenAI Responses
                    // `{type:"input_file", file_data:"data:...base64..."}`.
                    // `file_data` is always an upload payload, never a
                    // short MIME string (that rides on `media_type`, which
                    // stays visible as structural metadata), so redact
                    // unconditionally (min_len=0).
                    // Recurse on non-string values for forward-compat.
                    "file_data" => {
                        if entry.is_string() {
                            redact_long_string_leaf(entry, 0);
                        } else {
                            redact_value(entry, below);
                        }
                    }
                    // Media is named by `url` (Chat `image_url.url`) or by a
                    // string `*_url` member (Responses `image_url`,
                    // `file_url`, `audio_url`), in either spelling. Each
                    // carries either an `https://...` reference (safe) or a
                    // `data:<mime>;base64,<data>` URI (sensitive). Redact
                    // only the data URI form so plain URLs flow through
                    // unchanged.
                    key if names_an_address(key) => {
                        if let serde_json::Value::String(s) = entry {
                            if is_data_uri(s) && s.len() > 256 {
                                *entry = serde_json::Value::String(redacted_text(s));
                            }
                        } else {
                            redact_value(entry, below);
                        }
                    }
                    // Anthropic `metadata.user_id`: a JSON string carrying
                    // device_id / account_uuid / session_id. The session_id
                    // is a login-session secret (already elided in
                    // AnthropicApiConfig's Debug); collapse the leaf so it
                    // does not flow verbatim into a TRACE body. String leaf
                    // only; recurse otherwise.
                    //
                    // Reachability after the whole-`metadata`-object
                    // collapse above: `user_id` and `session_id` only ever
                    // appear NESTED under `metadata` on the wire shapes this
                    // module has seen, so that collapse already redacts
                    // them -- these two arms are now defense-in-depth only
                    // (a future caller flattening either to the top level
                    // would still hit them). `prompt_cache_key` and `user`
                    // are TOP-LEVEL fields, never nested under `metadata`,
                    // so their arms remain the only reachable path:
                    //   - `prompt_cache_key`: OpenAI's cache-partition key,
                    //     read as the body-fallback source in
                    //     `resolve_session_key`; a client that sets it to a
                    //     stable per-user string turns it into a persistent
                    //     user identifier.
                    //   - `user`: the canonical `ChatRequest.user` field
                    //     ("opaque end-user identifier forwarded upstream"),
                    //     serialized verbatim into the openai-compat
                    //     outgoing body and present as-is on any ingress
                    //     dialect's raw wire body.
                    "user_id" | "session_id" | "prompt_cache_key" | "user" => {
                        redact_text_in(entry, below);
                    }
                    _ => redact_value(entry, below),
                }
            }
        }
        _ => {}
    }
}

/// Whether a member named `key` holds an address, in either spelling.
fn names_an_address(key: &str) -> bool {
    let key = snake_case(key);
    key == "url" || key.ends_with("_url")
}

/// Whether `s` is a `data:` URI. A URI scheme has no case, and a URL parser
/// skips the control characters and spaces before it and every tab and line
/// break.
fn is_data_uri(s: &str) -> bool {
    s.trim_start_matches(|c| c <= ' ')
        .bytes()
        .filter(|b| !matches!(b, b'\t' | b'\n' | b'\r'))
        .take(5)
        .map(|b| b.to_ascii_lowercase())
        .eq(*b"data:")
}

/// `key` in snake case, so a member reads the same in either spelling.
fn snake_case(key: &str) -> std::borrow::Cow<'_, str> {
    if !key.bytes().any(|b| b.is_ascii_uppercase()) {
        return std::borrow::Cow::Borrowed(key);
    }
    let mut snake = String::with_capacity(key.len() + 4);
    for c in key.chars() {
        if c.is_ascii_uppercase() {
            snake.push('_');
        }
        snake.push(c.to_ascii_lowercase());
    }
    std::borrow::Cow::Owned(snake)
}

/// [`redact_block_fields`] on `map`, whose kind is its `type`, and on each
/// block it holds that is named by its member, as in a Converse body
/// (`{"document": {..}}`). The schema of a property is no block, whatever the
/// property's name.
fn redact_blocks(map: &mut serde_json::Map<String, serde_json::Value>, place: Place) {
    let kind = map.get("type").and_then(serde_json::Value::as_str);
    if let Some(kind) = kind.map(|kind| snake_case(kind).into_owned()) {
        redact_block_fields(map, &kind);
    }
    for (key, entry) in map.iter_mut() {
        if place == Place::SchemaNames && reads_as_a_schema(entry) {
            continue;
        }
        if let Some(block) = entry.as_object_mut() {
            redact_block_fields(block, &snake_case(key));
        }
    }
}

/// Redact the client- or model-written members of one block or item of
/// `kind` that the per-key sweep in [`redact_value`] does not cover.
fn redact_block_fields(map: &mut serde_json::Map<String, serde_json::Value>, kind: &str) {
    match kind {
        // The keys of a tool call's input are the model's too, so it goes
        // whole.
        "tool_use" | "server_tool_use" | "mcp_tool_use" => {
            if let Some(input) = map.get_mut("input") {
                *input = redacted_object();
            }
        }
        "document" => redact_block_texts(map, &["title", "context", "name"]),
        "file" => {
            redact_block_texts(map, &["filename", "file_data"]);
            if let Some(file) = map.get_mut("file") {
                redact_files(file, &["filename", "file_data"]);
            }
        }
        "input_file" => redact_block_texts(map, &["filename", "file_data"]),
        // The base64 content of an MCP embedded resource; its `text` is covered
        // by its key.
        "resource" => redact_block_texts(map, &["blob"]),
        "document_url" => redact_block_texts(map, &["document_name"]),
        "inline_data" | "file_data" => redact_block_texts(map, &["displayName", "display_name"]),
        // The `source` of a `search_result` is the client's own and stays.
        "search_result" => redact_block_texts(map, &["title", "context"]),
        "web_search_result" => redact_block_texts(map, &["title", "context", "url"]),
        "web_fetch_result" => redact_block_texts(map, &["url"]),
        _ => redact_tool_item_fields(map, kind),
    }
}

/// Redact each of `keys` that can hold text, at any length and in any form.
fn redact_block_texts(map: &mut serde_json::Map<String, serde_json::Value>, keys: &[&str]) {
    for key in keys {
        if let Some(entry) = map.get_mut(*key) {
            redact_text_value(entry);
        }
    }
}

/// [`redact_block_texts`] on a file or on each of a list. A bare string in
/// place of one can be its name, so it is hidden.
fn redact_files(entry: &mut serde_json::Value, keys: &[&str]) {
    match entry {
        serde_json::Value::Object(file) => redact_block_texts(file, keys),
        serde_json::Value::Array(files) => {
            for file in files {
                redact_files(file, keys);
            }
        }
        _ => redact_text_value(entry),
    }
}

/// [`redact_whole_value`], but for a null, a number or a boolean.
fn redact_text_value(entry: &mut serde_json::Value) {
    if entry.is_string() || entry.is_array() || entry.is_object() {
        redact_whole_value(entry);
    }
}

/// Model- or user-written text on tool-call and other items of `kind`
/// (Responses items, Chat tool calls and reasoning details, Anthropic result
/// blocks). Ids, names, statuses and an action's `type` stay visible.
fn redact_tool_item_fields(map: &mut serde_json::Map<String, serde_json::Value>, kind: &str) {
    match kind {
        // The generic `input` key also names the Responses request's
        // top-level item list, so this is gated on the item `type`.
        "custom_tool_call" => {
            if let Some(input) = map.get_mut("input") {
                redact_tool_payload(input);
            }
        }
        "local_shell_call" | "shell_call" => redact_shell_action(map),
        "custom" => redact_custom_tool_input(map),
        "apply_patch_call" => redact_child_keys(map, "operation", &["diff", "path"]),
        "code_interpreter_call" => redact_code_interpreter_call(map),
        "file_search_call" => redact_file_search_call(map),
        "computer_call" => redact_computer_actions(map),
        "mcp_call" => redact_keys(map, &["error"]),
        "mcp_approval_response" => redact_keys(map, &["reason"]),
        "reasoning.summary" => redact_keys(map, &["summary"]),
        _ if kind.starts_with("text_editor_code_execution_") && kind.ends_with("_result") => {
            redact_keys(map, &["lines"]);
        }
        // `url` too: an opened page's address can carry the query. So can
        // the address of a page found, so the source list goes whole.
        "web_search_call" => {
            redact_child_keys(map, "action", &["query", "queries", "pattern", "url"]);
            if let Some(sources) = map.get_mut("action").and_then(|a| a.get_mut("sources")) {
                *sources = redacted_object();
            }
            if let Some(results) = map.get_mut("results") {
                redact_page_text(results);
            }
        }
        "response.output_text.annotation.added" => {
            if let Some(annotation) = map.get_mut("annotation") {
                redact_page_text(annotation);
            }
        }
        "image_generation_call" => redact_keys(map, &["revised_prompt", "result"]),
        _ => {}
    }
}

/// The place a client gives a search, the text a reply quotes and the index
/// that points at it, the texts a reply stops at and the client's id for its
/// user, under any parent and in either spelling. Among the names of a schema,
/// a member that reads as a schema is the client's property of that name: it
/// stays, but for the values it gives.
fn redact_named_members(map: &mut serde_json::Map<String, serde_json::Value>, place: Place) {
    for (key, entry) in map.iter_mut() {
        if entry.is_null() {
            continue;
        }
        match snake_case(key).as_ref() {
            "user_location" | "lat_lng" | "web_search_options" | "cited_text"
            | "encrypted_index" | "citation" | "stop" | "stop_sequence" | "stop_sequences"
            | "safety_identifier"
                if place == Place::SchemaNames && reads_as_a_schema(entry) =>
            {
                redact_schema_values(entry);
            }
            "user_location" | "lat_lng" => redact_place(entry),
            "search_parameters" => redact_source_countries(entry),
            "web_search_options" => redact_search_options(entry),
            "cited_text" | "encrypted_index" => redact_whole_value(entry),
            "citation" => redact_citation(entry),
            "stop" | "stop_sequence" | "stop_sequences" | "safety_identifier" => {
                redact_texts(entry);
            }
            _ => {}
        }
    }
}

/// Hide a text or each text of a list. An object collapses whole; a value that
/// can hold no text stays.
fn redact_texts(entry: &mut serde_json::Value) {
    match entry {
        serde_json::Value::Array(elems) => elems.iter_mut().for_each(redact_texts),
        _ => redact_text_value(entry),
    }
}

/// Whether `v` is a JSON schema: it names a JSON type, or refers to or lists
/// other schemas. Any other form is read as a value.
fn reads_as_a_schema(v: &serde_json::Value) -> bool {
    const JSON_TYPES: [&str; 7] = [
        "string", "number", "integer", "boolean", "object", "array", "null",
    ];
    let names_a_type = |kind: &serde_json::Value| {
        kind.as_str()
            .is_some_and(|kind| JSON_TYPES.iter().any(|t| t.eq_ignore_ascii_case(kind)))
    };
    let by_type = match v.get("type") {
        Some(serde_json::Value::Array(kinds)) => {
            !kinds.is_empty() && kinds.iter().all(names_a_type)
        }
        Some(kind) => names_a_type(kind),
        None => false,
    };
    by_type
        || v.get("$ref").is_some_and(serde_json::Value::is_string)
        || ["anyOf", "oneOf", "allOf"]
            .iter()
            .any(|key| v.get(key).is_some_and(serde_json::Value::is_array))
}

/// Hide the values a schema, or a schema below it, gives for what it
/// describes.
fn redact_schema_values(schema: &mut serde_json::Value) {
    match schema {
        serde_json::Value::Array(schemas) => schemas.iter_mut().for_each(redact_schema_values),
        serde_json::Value::Object(map) => {
            for (keyword, entry) in map.iter_mut() {
                match keyword.as_str() {
                    "default" | "examples" | "example" | "enum" | "const" => {
                        redact_whole_value(entry);
                    }
                    _ => match (keyword_scope(keyword), entry) {
                        (KeyScope::Schema, below) => redact_schema_values(below),
                        (KeyScope::SchemaNames, serde_json::Value::Object(named)) => {
                            named.values_mut().for_each(redact_schema_values);
                        }
                        _ => {}
                    },
                }
            }
        }
        _ => {}
    }
}

/// A place, whole but for the label that says how exact it is.
fn redact_place(entry: &mut serde_json::Value) {
    if entry.is_object() {
        collapse_keeping_type(entry);
    } else {
        redact_whole_value(entry);
    }
}

/// The country a client limits each source of a search to.
fn redact_source_countries(parameters: &mut serde_json::Value) {
    let sources = parameters
        .get_mut("sources")
        .and_then(serde_json::Value::as_array_mut);
    for source in sources.into_iter().flatten() {
        if let Some(country) = source.get_mut("country").filter(|c| !c.is_null()) {
            redact_whole_value(country);
        }
    }
}

/// The Chat option that asks for a search: its size setting and its `type`
/// stay when they look like a label, its place goes, and any other member goes
/// with its name.
fn redact_search_options(entry: &mut serde_json::Value) {
    let Some(options) = entry.as_object_mut() else {
        redact_whole_value(entry);
        return;
    };
    let given = options.len();
    options.retain(|key, value| match snake_case(key).as_ref() {
        "search_context_size" | "type" => {
            value.is_null() || value.as_str().is_some_and(looks_like_a_label)
        }
        "user_location" => true,
        _ => false,
    });
    if options.len() < given {
        options.insert("redacted".to_owned(), serde_json::Value::Bool(true));
    }
}

/// [`redact_page_text`] on a citation or on each of a list. A value in place
/// of one goes whole.
fn redact_citation(entry: &mut serde_json::Value) {
    match entry {
        serde_json::Value::Object(_) => redact_page_text(entry),
        serde_json::Value::Array(elems) => elems.iter_mut().for_each(redact_citation),
        _ => redact_whole_value(entry),
    }
}

/// The members of a Gemini reply's candidate that hold the addresses of pages.
const GEMINI_PAGE_METADATA: [&str; 3] = [
    "groundingMetadata",
    "citationMetadata",
    "urlContextMetadata",
];

/// Whether a `search_results` value lists pages, itself or under `results`.
fn lists_pages(results: &serde_json::Value) -> bool {
    results.is_array()
        || results
            .get("results")
            .is_some_and(serde_json::Value::is_array)
}

/// Redact every string under `v` but a `type` and an id that look like a
/// label: what is left says how many pages or citations there are, of which
/// kind and at which position.
fn redact_page_text(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::String(_) => redact_long_string_leaf(v, 0),
        serde_json::Value::Array(elems) => elems.iter_mut().for_each(redact_page_text),
        serde_json::Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                let names_a_label = key == "type" || key == "id" || key.ends_with("_id");
                if !(names_a_label && value.as_str().is_some_and(looks_like_a_label)) {
                    redact_page_text(value);
                }
            }
        }
        _ => {}
    }
}

/// Most characters of an id or a type that stays visible among the pages of a
/// search.
const MAX_LABEL_CHARS: usize = 128;

/// Whether `text` can be an id or a type. No address with a path or a query
/// passes; a bare host name does.
fn looks_like_a_label(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_LABEL_CHARS
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

/// A shell call's `action`: the command text, its working directory and
/// the whole `env` bag.
fn redact_shell_action(map: &mut serde_json::Map<String, serde_json::Value>) {
    if let Some(action) = map.get_mut("action").and_then(|a| a.as_object_mut()) {
        redact_keys(action, &["command", "commands", "working_directory"]);
        if let Some(env) = action.get_mut("env") {
            *env = redacted_object();
        }
    }
}

/// A Chat `type:"custom"` tool call's `custom.input`.
fn redact_custom_tool_input(map: &mut serde_json::Map<String, serde_json::Value>) {
    if let Some(input) = map
        .get_mut("custom")
        .and_then(|c| c.as_object_mut())
        .and_then(|c| c.get_mut("input"))
    {
        redact_tool_payload(input);
    }
}

/// A code-interpreter call's `code` and the `logs` of each output.
fn redact_code_interpreter_call(map: &mut serde_json::Map<String, serde_json::Value>) {
    redact_keys(map, &["code"]);
    if let Some(outputs) = map.get_mut("outputs").and_then(|o| o.as_array_mut()) {
        for output in outputs.iter_mut().filter_map(|o| o.as_object_mut()) {
            redact_keys(output, &["logs"]);
        }
    }
}

/// A file search's `queries`, and the name and the client's own attributes of
/// each file it found. The found `text` is covered by its key.
fn redact_file_search_call(map: &mut serde_json::Map<String, serde_json::Value>) {
    redact_keys(map, &["queries"]);
    if let Some(results) = map.get_mut("results") {
        redact_files(results, &["filename", "attributes"]);
    }
}

/// Every action field but `type` (typed text, keys, paths, ...) can be
/// model-written, so `action` and each of `actions` collapse whole.
fn redact_computer_actions(map: &mut serde_json::Map<String, serde_json::Value>) {
    if let Some(action) = map.get_mut("action") {
        collapse_keeping_type(action);
    }
    if let Some(actions) = map.get_mut("actions").and_then(|a| a.as_array_mut()) {
        actions.iter_mut().for_each(collapse_keeping_type);
    }
}

/// Gemini parts carry no `type`: a `functionCall`'s `args` and a
/// `functionResponse`'s `response` are found by their parent key.
fn redact_gemini_tool_payloads(map: &mut serde_json::Map<String, serde_json::Value>) {
    if let Some(call) = map.get_mut("functionCall").and_then(|c| c.as_object_mut())
        && let Some(args) = call.get_mut("args")
    {
        redact_tool_payload(args);
    }
    if let Some(reply) = map
        .get_mut("functionResponse")
        .and_then(|r| r.as_object_mut())
        && let Some(response) = reply.get_mut("response")
    {
        redact_tool_payload(response);
    }
}

/// [`redact_keys`] on the object under `parent`, when there is one.
fn redact_child_keys(
    map: &mut serde_json::Map<String, serde_json::Value>,
    parent: &str,
    keys: &[&str],
) {
    if let Some(child) = map.get_mut(parent).and_then(|c| c.as_object_mut()) {
        redact_keys(child, keys);
    }
}

/// Replace `entry` with the opaque marker, keeping a `type` member that looks
/// like a label.
fn collapse_keeping_type(entry: &mut serde_json::Value) {
    let is_label = |kind: &&serde_json::Value| kind.as_str().is_some_and(looks_like_a_label);
    let kind = entry.get("type").filter(is_label).cloned();
    *entry = redacted_object();
    if let (Some(kind), Some(obj)) = (kind, entry.as_object_mut()) {
        obj.insert("type".to_owned(), kind);
    }
}

/// [`redact_string_or_recurse`] on each of `keys` present in `map`.
fn redact_keys(map: &mut serde_json::Map<String, serde_json::Value>, keys: &[&str]) {
    for key in keys {
        if let Some(entry) = map.get_mut(*key) {
            redact_string_or_recurse(entry);
        }
    }
}

/// A tool call's model-written payload: a string becomes
/// `<redacted len=N>`, and a structured value collapses whole to the opaque
/// marker, as `tool_use.input` does, since its keys are model-written too.
fn redact_tool_payload(entry: &mut serde_json::Value) {
    match entry {
        serde_json::Value::String(_) => redact_string_or_recurse(entry),
        serde_json::Value::Object(_) | serde_json::Value::Array(_) => {
            *entry = redacted_object();
        }
        _ => {}
    }
}

/// Replace a string leaf with `<redacted len=N>` (chars count); recurse
/// otherwise. Used by the keys whose value is "string OR structured":
/// `system`, `content`, `text`, `thinking`, etc.
///
/// Keystone of bare-string array redaction: when the value is an ARRAY reached UNDER a
/// content-bearing key, bare `Value::String` elements are themselves
/// redacted via [`redact_content_array`] (e.g. Anthropic
/// `content: ["..."]`, OpenAI Responses `system: ["..."]` shorthand,
/// the Responses response `output: ["..."]` rare flat form). This is
/// the ONLY place bare-string array redaction fires -- it is keyed off
/// the content-bearing key, NOT the generic Array arm in
/// [`redact_value`], so non-content arrays (model lists,
/// `anthropic_beta`, tool defs) are never over-redacted.
fn redact_string_or_recurse(entry: &mut serde_json::Value) {
    redact_text_in(entry, Place::Data);
}

/// [`redact_string_or_recurse`] on a value that stands in `place`.
fn redact_text_in(entry: &mut serde_json::Value, place: Place) {
    match entry {
        serde_json::Value::String(s) => {
            *entry = serde_json::Value::String(redacted_text(s));
        }
        serde_json::Value::Array(arr) => redact_content_array(arr, place.element()),
        _ => redact_value(entry, place),
    }
}

/// Redact the elements of an array reached UNDER a content-bearing key.
/// Each element is handled by type so a sentinel cannot slip through a
/// nested array: bare `Value::String` elements collapse to
/// `<redacted len=N>`; nested `Value::Array` elements recurse back
/// into this fn (preserving the content context so their own bare-string
/// elements still redact); `Value::Object` elements go through
/// [`redact_value`] so the existing per-key sweep fires on their inner
/// `text` / `arguments` / etc. leaves.
fn redact_content_array(arr: &mut [serde_json::Value], place: Place) {
    for elem in arr.iter_mut() {
        match elem {
            serde_json::Value::String(s) => {
                *elem = serde_json::Value::String(redacted_text(s));
            }
            serde_json::Value::Array(inner) => redact_content_array(inner, place.element()),
            _ => redact_value(elem, place),
        }
    }
}

/// The marker for `text`, which gives its length in characters. A marker
/// stays as it is: two rules can cover one string, and the length is that of
/// the text. Only the exact form written here counts as one, so a text that
/// reads like a marker and stays holds nothing but a number.
fn redacted_text(text: &str) -> String {
    let is_marker = text
        .strip_prefix("<redacted len=")
        .and_then(|rest| rest.strip_suffix('>'))
        .is_some_and(|len| len.parse::<usize>().is_ok_and(|n| n.to_string() == len));
    if is_marker {
        return text.to_owned();
    }
    format!("<redacted len={}>", text.chars().count())
}

/// Opaque placeholder for whole-object replacements (tool_use input,
/// Converse toolUse input, toolResult json content).
fn redacted_object() -> serde_json::Value {
    serde_json::json!({"redacted": true})
}

/// Collapse a string leaf to `<redacted len=N>` (chars count) when it is
/// a `Value::String` whose BYTE length is `>= min_len`. `min_len = 0`
/// redacts EVERY string regardless of length, including the empty string
/// (file_data, a guaranteed-payload leaf); a non-zero
/// threshold (256) redacts only strings of at least that many bytes,
/// skipping short MIME-type / metadata strings while still catching
/// base64 payloads (image/document source `data`). No-op on non-string
/// values. Base64 is ASCII so bytes == chars in practice for the
/// payload case.
fn redact_long_string_leaf(entry: &mut serde_json::Value, min_len: usize) {
    if let serde_json::Value::String(s) = entry
        && s.len() >= min_len
    {
        *entry = serde_json::Value::String(redacted_text(s));
    }
}

/// Emit a `tracing::trace!` line carrying the ingress request body
/// (direction 1: client -> routectl). Honors
/// `ROUTECTL_LOG_REDACT_PROMPTS=1`. Inherits the parent span's
/// `request_id` so a `grep request_id=<id>` correlates ingress ->
/// outgoing -> upstream -> egress in one pass.
pub fn trace_ingress_body(ingress: &str, body: &serde_json::Value) {
    if !tracing::event_enabled!(tracing::Level::TRACE) {
        return;
    }
    let safe = redact_prompts_in(body);
    let truncated = truncate_json_for_log(&safe, trace_body_cap());
    tracing::trace!(
        ingress,
        body = %truncated,
        "ingress request body"
    );
}

/// Emit a `tracing::trace!` line carrying the outgoing request body
/// for a given provider. Inherits the parent span's `request_id` so a
/// `grep request_id=<id>` correlates ingress -> outgoing -> upstream
/// response in a single pass.
///
/// Gated by `tracing::Level::TRACE` so production with the default
/// `info` level pays nothing. Operators flip to `trace` only during
/// active triage; CLAUDE.md "Triage recipes" documents the workflow
/// and the sensitivity caveat (bodies contain user prompts). Honors
/// `ROUTECTL_LOG_REDACT_PROMPTS=1`.
pub fn trace_outgoing_body(provider_kind: &str, provider_id: &str, body: &serde_json::Value) {
    if !tracing::event_enabled!(tracing::Level::TRACE) {
        return;
    }
    let safe = redact_prompts_in(body);
    let truncated = truncate_json_for_log(&safe, trace_body_cap());
    tracing::trace!(
        provider_kind,
        provider = provider_id,
        body = %truncated,
        "outgoing request body"
    );
}

/// Whether the TRACE body lines are on: the gate every `trace_*_body`
/// emitter here checks first. A caller that must build a body only to
/// trace it asks this before building, so the work is skipped wherever
/// the line would be.
pub fn body_trace_enabled() -> bool {
    tracing::event_enabled!(tracing::Level::TRACE)
}

/// Emit a `tracing::trace!` line carrying the upstream's deserialized
/// 2xx success body (direction 3 success path). Fires AFTER the body
/// parses but BEFORE routectl normalizes it, so operators see the wire
/// shape the upstream actually returned -- not routectl's post-processed
/// form. Honors `ROUTECTL_LOG_REDACT_PROMPTS=1`. Every string leaf and
/// key is then scrubbed with [`crate::scrub_upstream_value`] before the
/// cap, so the line is faithful except for the scrub's replacements.
/// 4xx/5xx error bodies are covered by [`debug_upstream_error_body`].
pub fn trace_upstream_success_body(
    provider_kind: &str,
    provider_id: &str,
    body: &serde_json::Value,
) {
    if !body_trace_enabled() {
        return;
    }
    let mut safe = redact_reply_with_flag(body, redact_enabled());
    crate::scrub_upstream_value(&mut safe);
    let truncated = truncate_json_for_log(&safe, trace_body_cap());
    tracing::trace!(
        provider_kind,
        provider = provider_id,
        body = %truncated,
        "upstream success body"
    );
}

/// Emit a `tracing::trace!` line carrying the egress response body
/// (direction 4: routectl -> client). Fires after the canonical
/// `ChatResponse` is serialized to wire JSON, so the trace shows what
/// the client actually receives. Honors `ROUTECTL_LOG_REDACT_PROMPTS=1`.
pub fn trace_egress_body(ingress: &str, body: &serde_json::Value) {
    if !body_trace_enabled() {
        return;
    }
    let safe = redact_reply_with_flag(body, redact_enabled());
    let truncated = truncate_json_for_log(&safe, trace_body_cap());
    tracing::trace!(
        ingress,
        body = %truncated,
        "egress response body"
    );
}

// ---------------------------------------------------------------------
// Header tracing (4 directions). Opt-in via ROUTECTL_TRACE_HEADERS,
// gated on TRACE. Secret-bearing headers are redacted before emission on
// dir-1 (ingress), dir-2 (outgoing request) and dir-3 (upstream
// response; also upstream-text scrubbed); every other header emits
// verbatim so fixture captures see the real client-side beta / version
// headers. dir-4 (egress) emits raw: those are routectl's own response
// headers and carry no upstream secret.
//
// PARSING CONTRACT (scripts/capture_fixtures.sh::extract_headers reads
// these lines back into per-request fixtures):
//   1. The four canonical message strings are the `HDR_MSG_*` consts
//      below. extract_headers greps the log for these EXACT strings;
//      renaming one here means updating the script's needles to match.
//   2. On every emitted line, `headers` MUST be the LAST structured
//      field (its JSON value runs to end-of-line). The script takes
//      everything after the first `headers=` to the line end. Keep the
//      `message = HDR_MSG_*` field FIRST and `headers = ...` LAST in
//      each trace! call so this holds regardless of subscriber field
//      ordering.
//   3. Values are emitted verbatim and the JSON is a single compact
//      string (serde_json escapes \n / \r), so a header value cannot
//      forge a second log line.
// ---------------------------------------------------------------------

/// Canonical dir-1 (client -> routectl) header-trace message. Part of
/// the parsing contract documented above and mirrored by
/// scripts/capture_fixtures.sh::extract_headers.
pub const HDR_MSG_INGRESS: &str = "ingress request headers";
/// Canonical dir-2 (routectl -> upstream) header-trace message. See the
/// header-trace section contract above.
pub const HDR_MSG_OUTGOING: &str = "outgoing request headers";
/// Canonical dir-3 (upstream -> routectl) header-trace message. See the
/// header-trace section contract above.
pub const HDR_MSG_UPSTREAM: &str = "upstream response headers";
/// Canonical dir-4 (routectl -> client) header-trace message. See the
/// header-trace section contract above.
pub const HDR_MSG_EGRESS: &str = "egress response headers";

/// Pure gate decision shared by the four `trace_*_headers` emitters:
/// emit only when header tracing is opted in AND the subscriber has
/// TRACE enabled. Extracted as a pure fn (no env reads, no global
/// state) so both arms are unit-testable without touching the
/// process-frozen [`header_trace_enabled`] `OnceLock` or installing a
/// shared tracing subscriber.
const fn header_trace_should_emit(header_trace_on: bool, trace_level_on: bool) -> bool {
    header_trace_on && trace_level_on
}

/// Build a JSON ARRAY of `[name, value]` two-element arrays from a
/// sequence of header pairs. An array (not an object) so iteration
/// ORDER and DUPLICATE names (`set-cookie`, repeated `via`, ...)
/// survive the round-trip; a JSON object would silently collapse
/// duplicates and reorder keys. Values decode with
/// `String::from_utf8_lossy` so a non-UTF-8 byte (rare but legal on
/// the wire) becomes the replacement char rather than dropping the
/// header.
///
/// Call sites pass plain `&str` / `&[u8]` (e.g.
/// `map.iter().map(|(k, v)| (k.as_str(), v.as_bytes()))`), which keeps
/// core decoupled from the axum / reqwest `http` crate version --
/// only the standard-library types cross the boundary.
pub fn headers_to_json<'a>(
    pairs: impl IntoIterator<Item = (&'a str, &'a [u8])>,
) -> serde_json::Value {
    serde_json::Value::Array(
        pairs
            .into_iter()
            .map(|(name, value)| {
                serde_json::Value::Array(vec![
                    serde_json::Value::String(name.to_string()),
                    serde_json::Value::String(String::from_utf8_lossy(value).into_owned()),
                ])
            })
            .collect(),
    )
}

/// Header names whose VALUES carry a secret and MUST be redacted before
/// any log emission, in EITHER direction (outgoing request or upstream
/// response). Compared case-insensitively.
///
/// `authorization`            -- `Bearer <jwt>` for OAuth-managed
///                                providers (codex / chatgpt-oauth,
///                                anthropic-oauth) and api-key bearer.
/// `x-api-key`                -- Anthropic-API key.
/// `x-goog-api-key`           -- Google Gemini API key.
/// `proxy-authorization`      -- mirror of `authorization` for
///                                proxy-tunneled requests.
/// `set-cookie` / `cookie`    -- session credentials on either
///                                direction (response sets, request
///                                echoes back).
/// `x-routectl-mitm-proxied`  -- carries the MITM front-proxy's
///                                per-process seam nonce (see
///                                `routectl_cli::ingress::MitmSeamNonce`);
///                                not a credential, but an unguessable
///                                value whose whole purpose is staying
///                                out of anything a caller can observe.
/// `api-key`                  -- Azure OpenAI api key.
/// `cf-aig-authorization`     -- Cloudflare AI Gateway auth token.
/// `ocp-apim-subscription-key`-- Azure API Management subscription key.
/// `cf-access-jwt-assertion`  -- Cloudflare Access signed-JWT identity
///                                assertion: a replayable bearer of the
///                                caller's identity claims.
/// `x-goog-iap-jwt-assertion` -- Google IAP signed-JWT identity
///                                assertion: same replay/identity risk.
///
/// `scripts/scrub-fixture.sh` carries a REPLICA of these rules (it scans
/// captured header JSON from shell, without linking this crate). Adding a
/// name here without a covering substring there reopens a hole in the
/// fixture scrub gate, so
/// `scrub_gate_credential_substrings_cover_every_redacted_header_name`
/// asserts the coverage mechanically.
const REDACT_HEADER_NAMES: &[&str] = &[
    "authorization",
    "x-api-key",
    "x-goog-api-key",
    "proxy-authorization",
    "set-cookie",
    "cookie",
    "x-routectl-mitm-proxied",
    "api-key",
    "cf-aig-authorization",
    "ocp-apim-subscription-key",
    "cf-access-jwt-assertion",
    "x-goog-iap-jwt-assertion",
];

/// `x-amz-*` sub-headers that are SIGNING METADATA, not secrets, and
/// must stay visible for operator triage of SigV4-signed Bedrock
/// requests. Everything else under the `x-amz-` prefix (notably
/// `x-amz-security-token`, the STS session credential) is redacted.
const X_AMZ_VISIBLE: &[&str] = &["x-amz-date", "x-amz-content-sha256"];

/// OpenAI's operational QUOTA headers: numeric rate-limit limits, counts,
/// and reset durations -- NOT secrets. `docs/LOGGING.md` promises they
/// stay visible for operator triage. They carry the `token` substring, so
/// they are allowlisted ahead of the credential pattern (which would
/// otherwise redact them). Values are numbers/durations, never tokens.
const X_RATELIMIT_TOKENS_VISIBLE: &[&str] = &[
    "x-ratelimit-limit-tokens",
    "x-ratelimit-remaining-tokens",
    "x-ratelimit-reset-tokens",
];

/// True if the given header name carries a secret value that a header
/// trace MUST redact, in either direction. Case-insensitive --
/// `Authorization`, `AUTHORIZATION`, and `authorization` all match.
///
/// Fail-CLOSED: beyond the fixed `REDACT_HEADER_NAMES` set and the
/// `x-amz-` prefix rule, any header whose name matches the
/// credential-shaped pattern of `header_name_looks_credential` also
/// redacts, so an unlisted vendor credential (`x-vendor-secret`,
/// `x-foo-token`, a `-key`-suffixed api key, a `*-jwt-*` / `*-assertion`
/// identity assertion) never flows verbatim into a trace. Two
/// visible-allowlists are checked FIRST and win over every redaction rule
/// -- including the pattern: the non-secret `X_AMZ_VISIBLE` signing
/// metadata (`x-amz-date`, `x-amz-content-sha256`) and the
/// `X_RATELIMIT_TOKENS_VISIBLE` operational quota headers, both of which
/// stay operator-visible.
pub fn is_redact_header(name: &str) -> bool {
    let lc = name.to_ascii_lowercase();
    if X_AMZ_VISIBLE.contains(&lc.as_str()) {
        return false;
    }
    // OpenAI quota headers are non-secret numeric limits/counts/durations
    // that must stay visible; allowlist them ahead of the credential
    // pattern, which would otherwise redact them on the `token` substring.
    if X_RATELIMIT_TOKENS_VISIBLE.contains(&lc.as_str()) {
        return false;
    }
    if REDACT_HEADER_NAMES.contains(&lc.as_str()) {
        return true;
    }
    if lc.starts_with("x-amz-") {
        return true;
    }
    header_name_looks_credential(&lc)
}

/// True if a lowercased header name is credential-SHAPED and so must
/// redact under the fail-closed fallback, even when the exact name is not
/// in [`REDACT_HEADER_NAMES`]. Errs toward over-redaction: a header trace
/// is double-opt-in (`ROUTECTL_TRACE_HEADERS` + TRACE), so a benign header
/// caught here costs an operator one masked value, while a missed
/// credential leaks a live secret into log archives.
///
/// The `session` forms are the credential shapes (`session-key`,
/// `session_key`, `sessionkey`) -- NOT bare `session`, which would mask
/// the non-secret `x-claude-code-session-id` correlation header that must
/// stay visible for the fixture-capture pipeline.
fn header_name_looks_credential(lc: &str) -> bool {
    lc.contains("authorization")
        || lc.contains("authentication")
        || lc.contains("api-key")
        || lc.contains("apikey")
        || lc.contains("api_key")
        || lc.contains("token")
        || lc.contains("secret")
        || lc.contains("bearer")
        || lc.contains("jwt")
        || lc.contains("assertion")
        || lc.contains("session-key")
        || lc.contains("session_key")
        || lc.contains("sessionkey")
        || lc.ends_with("-key")
}

/// Replacement value for `Bearer <token>` Authorization headers. Keeps
/// the scheme prefix so an operator reading the trace can confirm the
/// scheme was set without exposing the token.
const REDACTED_BEARER: &str = "Bearer [REDACTED]";

/// Replacement value for any other secret-carrying header (raw api key,
/// non-Bearer `Authorization`, etc.).
const REDACTED_SECRET: &str = "[REDACTED]";

/// Redact a single secret-carrying header value. Bearer-scheme
/// `authorization` values keep the literal `"Bearer "` prefix so the
/// scheme remains visible in traces; everything else collapses to a
/// bare `[REDACTED]`. Pure fn -- no allocation when the input would
/// echo back unchanged is NOT a goal; this only runs on the redaction
/// path of the outgoing-headers trace, which is itself opt-in via
/// `ROUTECTL_TRACE_HEADERS`.
fn redact_header_value(value: &str) -> String {
    // Match `Bearer <something>` case-insensitively on the scheme. We
    // do NOT anchor on the trailing token because some upstreams
    // accept `Bearer ` followed by either a JWT or an opaque key, and
    // we want both shapes to redact identically.
    let trimmed = value.trim_start();
    if trimmed
        .as_bytes()
        .get(..7)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"Bearer "))
    {
        return REDACTED_BEARER.to_string();
    }
    REDACTED_SECRET.to_string()
}

/// Walk a `[[name, value], ...]` JSON array (the shape produced by
/// [`headers_to_json`]) and replace the `value` half of every pair
/// whose `name` matches [`is_redact_header`] (case-insensitive).
/// Bidirectional -- used by both the outgoing-request (dir-2) and
/// upstream-response (dir-3) header traces. Mutates in place. Other
/// entries (and any non-pair shape that slipped in) are left untouched.
pub(crate) fn redact_header_values(headers: &mut serde_json::Value) {
    let Some(arr) = headers.as_array_mut() else {
        return;
    };
    for entry in arr.iter_mut() {
        let Some(pair) = entry.as_array_mut() else {
            continue;
        };
        if pair.len() < 2 {
            continue;
        }
        let name_is_secret = pair[0].as_str().is_some_and(is_redact_header);
        if !name_is_secret {
            continue;
        }
        let redacted = match pair[1].as_str() {
            Some(v) => redact_header_value(v),
            None => REDACTED_SECRET.to_string(),
        };
        pair[1] = serde_json::Value::String(redacted);
    }
}

/// Emit a `tracing::trace!` line carrying the ingress request headers
/// (direction 1: client -> routectl). Opt-in via
/// `ROUTECTL_TRACE_HEADERS=1` and gated on TRACE so the default `info`
/// level pays nothing. Bearer JWTs and api keys in `authorization` /
/// `x-api-key` / `proxy-authorization` (and the other names
/// `redact_header_values` covers) are redacted before emission so
/// `journalctl` / log archives -- and the fixture-capture rig, which
/// parses this same trace line -- never carry a live client session
/// token. Other headers (anthropic-beta, anthropic-version, the
/// session-id header, ...) emit verbatim since they are not secrets.
/// The JSON is emitted as a single compact string (`serde_json`
/// escapes `\n`/`\r`, so the value stays single-line and cannot forge
/// log lines) and is the LAST field on the line.
pub fn trace_ingress_headers(ingress: &str, headers: &serde_json::Value) {
    if !header_trace_should_emit(
        header_trace_enabled(),
        tracing::event_enabled!(tracing::Level::TRACE),
    ) {
        return;
    }
    let mut redacted = headers.clone();
    redact_header_values(&mut redacted);
    tracing::trace!(
        message = HDR_MSG_INGRESS,
        ingress,
        headers = %serde_json::to_string(&redacted).unwrap_or_default(),
    );
}

/// Emit a `tracing::trace!` line carrying the outgoing request headers
/// for a given provider (direction 2: routectl -> upstream). Opt-in via
/// `ROUTECTL_TRACE_HEADERS=1`; gated on TRACE. Bearer JWTs and api keys
/// in `authorization` / `x-api-key` / `proxy-authorization` are
/// redacted before emission via `redact_header_values` so
/// `journalctl` / log archives never carry a live access token. Other
/// headers (anthropic-beta, anthropic-version, originator, ...) emit
/// verbatim since they are not secrets and the fixture-capture
/// pipeline depends on the round-trip. `headers` is the LAST field on
/// the line.
pub fn trace_outgoing_headers(provider_kind: &str, id: &str, headers: &serde_json::Value) {
    if !header_trace_should_emit(
        header_trace_enabled(),
        tracing::event_enabled!(tracing::Level::TRACE),
    ) {
        return;
    }
    let mut redacted = headers.clone();
    redact_header_values(&mut redacted);
    tracing::trace!(
        message = HDR_MSG_OUTGOING,
        provider_kind,
        provider = id,
        headers = %serde_json::to_string(&redacted).unwrap_or_default(),
    );
}

/// Emit a `tracing::trace!` line carrying the upstream response headers
/// (direction 3: upstream -> routectl). Opt-in via
/// `ROUTECTL_TRACE_HEADERS=1`; gated on TRACE. Secret-bearing headers
/// (`set-cookie` session credentials, an `authorization` echo, the
/// `x-amz-security-token` STS credential) are redacted via
/// `redact_header_values` before emission so a response header cannot
/// leak a replayable secret into the log. Every name and value is then
/// scrubbed with [`crate::scrub_upstream_value`], so a credential an
/// upstream echoes under any other header name is redacted too. Non-secret
/// headers (rate-limit metadata, `x-amz-date`, ...) round-trip verbatim. See
/// [`trace_ingress_headers`] for the single-line rationale. `headers`
/// is the LAST field on the line.
pub fn trace_upstream_response_headers(provider_kind: &str, id: &str, headers: &serde_json::Value) {
    if !header_trace_should_emit(
        header_trace_enabled(),
        tracing::event_enabled!(tracing::Level::TRACE),
    ) {
        return;
    }
    let mut redacted = headers.clone();
    redact_header_values(&mut redacted);
    crate::scrub_upstream_value(&mut redacted);
    tracing::trace!(
        message = HDR_MSG_UPSTREAM,
        provider_kind,
        provider = id,
        headers = %serde_json::to_string(&redacted).unwrap_or_default(),
    );
}

/// Emit a `tracing::trace!` line carrying the egress response headers
/// (direction 4: routectl -> client). Opt-in via
/// `ROUTECTL_TRACE_HEADERS=1`; gated on TRACE. RAW -- these are
/// routectl's own outbound response headers and carry no upstream
/// secret, so no redaction runs. See [`trace_outgoing_headers`] for
/// the single-line JSON rationale shared by all four emitters.
/// `headers` is the LAST field on the line.
pub fn trace_egress_headers(ingress: &str, headers: &serde_json::Value) {
    if !header_trace_should_emit(
        header_trace_enabled(),
        tracing::event_enabled!(tracing::Level::TRACE),
    ) {
        return;
    }
    tracing::trace!(
        message = HDR_MSG_EGRESS,
        ingress,
        headers = %serde_json::to_string(headers).unwrap_or_default(),
    );
}

/// Stable subset of request-body fields that the operator's
/// structural validator (smart heartbeat) needs to confirm wire-shape
/// invariants WITHOUT trying to grep through a truncated 16 KB body
/// blob.
///
/// Field-name stability contract: the field names emitted by
/// [`trace_structural_summary`] are operator-facing API. Adding a new
/// field is allowed without a major bump; renaming or removing an
/// existing field is a breaking change and requires a CLAUDE.md entry
/// under "Triage trace-level surfaces". Treat as a v-minor bump.
///
/// All fields are prompt-content-free by design. Counts are emitted in
/// place of arrays; opaque shape discriminators are emitted in place
/// of arbitrary string values (`thinking_shape`, `tool_choice_shape`).
/// The exception is `anthropic_beta` which is a small list of
/// operator-greppable enum-like flags.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StructuralSummary {
    /// Request model identifier.
    pub model: Option<String>,
    /// Requested `max_tokens`.
    pub max_tokens: Option<u32>,
    /// One of `"enabled:<budget>"`, `"adaptive:<effort>"`, or None.
    /// The raw budget integer and effort string are encoded into the
    /// discriminator so the field stays a single string-typed value.
    pub thinking_shape: Option<String>,
    /// `output_config.effort` verbatim (when present).
    pub output_config_effort: Option<String>,
    /// One of `"auto"`, `"required"`, `"none"`, `"function:<name>"`,
    /// `"object:<discriminator>"`, or None.
    pub tool_choice_shape: Option<String>,
    /// Walk count of `cache_control` keys anywhere in the body
    /// (system + messages + tools + top-level + any future
    /// forward-compat extras that carry one). The recursive walk
    /// matches the canonical's actual cache-control surface: the
    /// auto-cache top-level breakpoint counts alongside the
    /// per-block breakpoints.
    pub cache_control_count: u32,
    /// `messages.len()` (or `input.len()` for Responses-shape bodies).
    pub messages_len: u32,
    /// `tools.len()`.
    pub tools_len: u32,
    /// The `anthropic_beta` array verbatim if non-empty. Small +
    /// operator-greppable enum-like flag set.
    pub anthropic_beta: Vec<String>,
    /// Sorted top-level keys of `provider_extras` if present (for
    /// forward-compat sweep visibility).
    pub provider_extras_keys: Vec<String>,
    /// Whether streaming was requested.
    pub stream: Option<bool>,
}

/// Walk `body` (a request-side JSON value) and extract a stable set of
/// structural fields for diagnosis. Pure function, no side effects --
/// the TRACE emit lives in [`trace_structural_summary`]. Designed so
/// unit tests can pin every field without touching a tracing harness.
///
/// Tolerates missing keys (returns the type's default). Tolerates
/// type-mismatch (e.g. `model: 5` rather than a string) by returning
/// None for that field.
pub(crate) fn extract_structural_summary(body: &serde_json::Value) -> StructuralSummary {
    let obj = match body.as_object() {
        Some(o) => o,
        None => return StructuralSummary::default(),
    };

    let model = obj
        .get("model")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let max_tokens = obj
        .get("max_tokens")
        .and_then(serde_json::Value::as_u64)
        .map(|n| n as u32);
    let stream = obj.get("stream").and_then(serde_json::Value::as_bool);

    let thinking_shape = obj.get("thinking").and_then(|t| t.as_object()).map(|t| {
        match t.get("type").and_then(|v| v.as_str()) {
            Some("enabled") => {
                let budget = t
                    .get("budget_tokens")
                    .and_then(serde_json::Value::as_u64)
                    .map_or_else(|| "?".to_string(), |n| n.to_string());
                format!("enabled:{budget}")
            }
            Some("adaptive") => {
                // Adaptive thinking pairs with `output_config.effort`;
                // the discriminator pulls that effort string into the
                // shape so the structural value is self-contained.
                let effort = obj
                    .get("output_config")
                    .and_then(|v| v.as_object())
                    .and_then(|o| o.get("effort"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("?");
                format!("adaptive:{effort}")
            }
            Some(other) => other.to_string(),
            None => "absent".to_string(),
        }
    });

    let output_config_effort = obj
        .get("output_config")
        .and_then(|v| v.as_object())
        .and_then(|o| o.get("effort"))
        .and_then(|v| v.as_str())
        .map(str::to_string);

    let tool_choice_shape = obj.get("tool_choice").map(|v| match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Object(o) => {
            // OpenAI nested shape: {type:"function", function:{name:"X"}}
            // Anthropic / OpenAI Responses flat shape: {type:"function", name:"X"}
            let kind = o.get("type").and_then(|v| v.as_str());
            let nested_name = o
                .get("function")
                .and_then(|f| f.as_object())
                .and_then(|fo| fo.get("name"))
                .and_then(|n| n.as_str());
            let flat_name = o.get("name").and_then(|v| v.as_str());
            let name = nested_name.or(flat_name);
            match (kind, name) {
                (Some("function"), Some(n)) => format!("function:{n}"),
                (Some(t), _) => format!("object:{t}"),
                (None, _) => "object:?".to_string(),
            }
        }
        _ => "other".to_string(),
    });

    let cache_control_count = count_cache_control(body);

    // Messages-shape bodies (Anthropic + openai-compat ingress) use
    // `messages`; Responses-shape bodies use `input`. Either field
    // contributes to `messages_len`; assume only one is present.
    let messages_len = obj
        .get("messages")
        .or_else(|| obj.get("input"))
        .and_then(|v| v.as_array())
        .map_or(0, |a| a.len() as u32);

    let tools_len = obj
        .get("tools")
        .and_then(|v| v.as_array())
        .map_or(0, |a| a.len() as u32);

    let anthropic_beta = obj
        .get("anthropic_beta")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    let mut provider_extras_keys: Vec<String> = obj
        .get("provider_extras")
        .and_then(|v| v.as_object())
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    provider_extras_keys.sort();

    StructuralSummary {
        model,
        max_tokens,
        thinking_shape,
        output_config_effort,
        tool_choice_shape,
        cache_control_count,
        messages_len,
        tools_len,
        anthropic_beta,
        provider_extras_keys,
        stream,
    }
}

/// Recursive walk over `v` counting every object map that carries a
/// `cache_control` key. Counts the key itself (one per object that has
/// it) rather than the keys-on-leaves it might decompose into.
fn count_cache_control(v: &serde_json::Value) -> u32 {
    let mut count: u32 = 0;
    walk_cache_control(v, &mut count);
    count
}

fn walk_cache_control(v: &serde_json::Value, count: &mut u32) {
    match v {
        serde_json::Value::Object(map) => {
            if map.contains_key("cache_control") {
                *count += 1;
            }
            for (_, child) in map {
                walk_cache_control(child, count);
            }
        }
        serde_json::Value::Array(arr) => {
            for elem in arr {
                walk_cache_control(elem, count);
            }
        }
        _ => {}
    }
}

/// Emit a single TRACE line summarizing the structural shape of a
/// REQUEST-side body, so the operator's smart-heartbeat validator can
/// grep stable field names without fighting the 16 KB body cap.
///
/// `direction` is `"ingress"` (direction 1: client -> routectl) or
/// `"outgoing"` (direction 2: routectl -> upstream). `kind` and `id`
/// reuse the body-trace helpers' semantics:
///   - For direction 1 (`"ingress"`), pass `kind = "ingress"` and
///     `id` = the ingress name (`"openai"` / `"anthropic"`).
///   - For direction 2 (`"outgoing"`), pass `kind` = the provider-kind
///     literal (`"openai-compat"` etc.) and `id` = the provider id.
///
/// Scope: REQUEST bodies only. Response bodies have different
/// structure and the operator's validator only consumes request-side
/// summaries. Skip directions 3 and 4 deliberately.
///
/// Field-name stability: see [`StructuralSummary`]. Renaming or
/// removing fields requires a CLAUDE.md note; adding new fields is
/// allowed without ceremony.
pub fn trace_structural_summary(direction: &str, kind: &str, id: &str, body: &serde_json::Value) {
    if !tracing::event_enabled!(tracing::Level::TRACE) {
        return;
    }
    let s = extract_structural_summary(body);
    // Every client-controlled string passes through `sanitize_for_log`
    // before reaching tracing. `model`, the `effort` substring of
    // `thinking_shape`, `output_config_effort`, the function-name
    // substring of `tool_choice_shape`, and the entries of
    // `anthropic_beta` / `provider_extras_keys` are all controllable
    // by an authenticated client; a malicious payload with control
    // characters or oversize content would otherwise mangle TRACE
    // log lines the operator's smart-heartbeat validator depends on.
    let model = sanitize_for_log(s.model.as_deref().unwrap_or(""));
    let thinking_shape = sanitize_for_log(s.thinking_shape.as_deref().unwrap_or(""));
    let output_config_effort = sanitize_for_log(s.output_config_effort.as_deref().unwrap_or(""));
    let tool_choice_shape = sanitize_for_log(s.tool_choice_shape.as_deref().unwrap_or(""));
    let anthropic_beta = sanitize_for_log(&s.anthropic_beta.join(","));
    let provider_extras_keys = sanitize_for_log(&s.provider_extras_keys.join(","));
    tracing::trace!(
        direction,
        kind,
        id,
        model = %model,
        max_tokens = s.max_tokens.unwrap_or(0),
        thinking_shape = %thinking_shape,
        output_config_effort = %output_config_effort,
        tool_choice_shape = %tool_choice_shape,
        cache_control_count = s.cache_control_count,
        messages_len = s.messages_len,
        tools_len = s.tools_len,
        anthropic_beta = %anthropic_beta,
        provider_extras_keys = %provider_extras_keys,
        stream = s.stream.unwrap_or(false),
        "structural summary"
    );
}

/// Emit a single TRACE line summarizing a streaming response at
/// termination. NOT a per-chunk firehose: chunk_count + final
/// finish_reason + final usage are typically the only fields operators
/// need to triage a streaming session, and per-chunk dumps flood the
/// log without adding signal.
///
/// `direction` is the literal `"upstream"` (provider-side wrapper)
/// or `"egress"` (ingress-side after wire rendering). `kind` and `id`
/// reuse provider-kind/provider-id semantics; for the egress side,
/// pass `kind = "ingress"` and `id` = the ingress name (`"openai"` /
/// `"anthropic"`).
///
/// Field names are flat numeric (`chunks=`, `finish_reason=`,
/// `prompt_tokens=`, `completion_tokens=`, `total_tokens=`) so a
/// `grep body=` only hits actual body lines, never the summary.
pub fn trace_stream_summary(
    direction: &str,
    kind: &str,
    id: &str,
    chunk_count: u64,
    finish_reason: Option<&str>,
    usage: Option<&crate::Usage>,
) {
    if !tracing::event_enabled!(tracing::Level::TRACE) {
        return;
    }
    let prompt_tokens = usage.map_or(0, |u| u.prompt_tokens);
    let completion_tokens = usage.map_or(0, |u| u.completion_tokens);
    let total_tokens = usage.map_or(0, |u| u.total_tokens);
    tracing::trace!(
        direction,
        kind,
        id,
        chunks = chunk_count,
        finish_reason = finish_reason.unwrap_or("unknown"),
        prompt_tokens,
        completion_tokens,
        total_tokens,
        "stream summary"
    );
}

/// Wrap a `Stream<Item = Result<ChatChunk>>` so that on termination
/// (clean exit OR consumer drop) a single [`trace_stream_summary`]
/// line fires. Provider-side stream impls call this once before
/// returning the BoxStream so operators get one summary per session
/// without per-provider boilerplate.
///
/// Each yielded `Ok(chunk)` is observed before forwarding: chunk count
/// increments; `last_finish_reason` updates from the most recent
/// non-None value across `chunk.choices`; usage tracks last-wins on
/// each `UsageDelta` field. Errors flow through unchanged.
///
/// Direction is `"upstream"` for provider wrappers; `"egress"` should
/// keep using the inline pattern in the ingress driver since the
/// ingress side wraps an mpsc::Receiver around SSE rendering rather
/// than a `Stream<ChatChunk>` directly.
pub fn wrap_stream_with_summary<S>(
    stream: S,
    direction: &'static str,
    kind: &'static str,
    id: String,
) -> futures::stream::BoxStream<'static, crate::Result<crate::ChatChunk>>
where
    S: futures::Stream<Item = crate::Result<crate::ChatChunk>> + Send + 'static,
{
    Box::pin(StreamWithSummary {
        inner: Box::pin(stream),
        chunks: 0,
        last_finish: None,
        last_prompt: 0,
        last_completion: 0,
        last_total: 0,
        direction,
        kind,
        id,
        emitted: false,
    })
}

struct StreamWithSummary {
    inner: futures::stream::BoxStream<'static, crate::Result<crate::ChatChunk>>,
    chunks: u64,
    last_finish: Option<String>,
    last_prompt: u32,
    last_completion: u32,
    last_total: u32,
    direction: &'static str,
    kind: &'static str,
    id: String,
    emitted: bool,
}

impl StreamWithSummary {
    fn emit_summary(&mut self) {
        if self.emitted {
            return;
        }
        self.emitted = true;
        let usage = (self.last_prompt != 0 || self.last_completion != 0 || self.last_total != 0)
            .then_some(crate::Usage {
                prompt_tokens: self.last_prompt,
                completion_tokens: self.last_completion,
                total_tokens: self.last_total,
                ..Default::default()
            });
        trace_stream_summary(
            self.direction,
            self.kind,
            &self.id,
            self.chunks,
            self.last_finish.as_deref(),
            usage.as_ref(),
        );
    }
}

impl futures::Stream for StreamWithSummary {
    type Item = crate::Result<crate::ChatChunk>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        // BoxStream is Pin<Box<...>> which is Unpin, so the rest of
        // the fields can be accessed safely via Pin::get_mut.
        let this = self.as_mut().get_mut();
        match this.inner.as_mut().poll_next(cx) {
            std::task::Poll::Ready(Some(item)) => {
                if let Ok(chunk) = &item {
                    this.chunks += 1;
                    // Last-wins on the most recent choice carrying a
                    // finish_reason; some providers emit empty choices
                    // before the terminal one.
                    for choice in chunk.choices.iter().rev() {
                        if let Some(fr) = &choice.finish_reason {
                            this.last_finish = Some(fr.clone());
                            break;
                        }
                    }
                    if let Some(u) = &chunk.usage {
                        if let Some(p) = u.prompt_tokens {
                            this.last_prompt = p;
                        }
                        if let Some(c) = u.completion_tokens {
                            this.last_completion = c;
                        }
                        if let Some(t) = u.total_tokens {
                            this.last_total = t;
                        }
                    }
                }
                std::task::Poll::Ready(Some(item))
            }
            std::task::Poll::Ready(None) => {
                this.emit_summary();
                std::task::Poll::Ready(None)
            }
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

impl Drop for StreamWithSummary {
    fn drop(&mut self) {
        // Consumer dropped the stream early (cancellation, axum
        // disconnect). Emit the partial summary so operators can see
        // where the cancellation landed.
        self.emit_summary();
    }
}

/// Emit a `tracing::debug!` line carrying the full upstream error
/// body on a 4xx/5xx response. The provider's existing WARN with
/// `body_excerpt` (capped at `MAX` chars via [`sanitize_for_log`])
/// stays at WARN so `routectl-warn.log` remains scannable; this DEBUG
/// line gives operators the full picture (capped at 4 KB) when they
/// flip log level during triage. Inherits parent span for `request_id`
/// correlation.
///
/// HTML pages from misconfigured proxies / CDN error pages are
/// collapsed via [`sanitize_upstream_body_with_cap`] so the log
/// doesn't fill with markup. Reasoning-replay carry artifacts an upstream
/// echoes back never reach a DEBUG body, and with
/// `ROUTECTL_LOG_REDACT_PROMPTS` on it shows what [`hidden_error_text`]
/// leaves.
pub fn debug_upstream_error_body(provider_kind: &str, provider_id: &str, status: u16, body: &str) {
    if !tracing::event_enabled!(tracing::Level::DEBUG) {
        return;
    }
    let shown = hidden_error_text(body).map_or_else(
        || clean_upstream_error_body(body),
        |hidden| cut_for_log(hidden, MAX_DEBUG_BODY_BYTES),
    );
    emit_upstream_error_body(provider_kind, provider_id, status, &shown);
}

/// [`debug_upstream_error_body`] for `text` routectl wrote in place of a body
/// it does not show. It holds no words of the provider, so
/// `ROUTECTL_LOG_REDACT_PROMPTS` leaves it readable.
pub fn debug_upstream_error_summary(
    provider_kind: &str,
    provider_id: &str,
    status: u16,
    text: &str,
) {
    if tracing::event_enabled!(tracing::Level::DEBUG) {
        let shown = clean_upstream_error_body(text);
        emit_upstream_error_body(provider_kind, provider_id, status, &shown);
    }
}

fn emit_upstream_error_body(provider_kind: &str, provider_id: &str, status: u16, body: &str) {
    tracing::debug!(
        provider_kind,
        provider = provider_id,
        status,
        body = %body,
        "upstream error body"
    );
}

/// Build the log-safe form of an upstream error body for the DEBUG line.
///
/// A JSON error envelope can echo the request's reasoning-replay carry
/// artifacts (encrypted_content, a thinking signature, redacted_thinking
/// data, a reasoning item id) and credentials. Parseable bodies have them
/// redacted, whatever the prompt-redaction knob says, before serializing
/// and capping; the knob's own rule is the caller's. serde_json escapes
/// control chars, so the forged-log-line concern is handled by serialization on this path. The JSON test is the
/// shared [`read_error_json_body`] one, so a JSON-looking body that cannot
/// be redacted renders its fixed marker here too. Non-JSON bodies fall
/// back to the HTML-collapse + control-char-strip path. Both paths scrub
/// upstream-authored text ([`crate::scrub_upstream_value`] on the parsed
/// leaves, [`crate::scrub_upstream_text`] on the whole text) before any cap.
pub(crate) fn clean_upstream_error_body(body: &str) -> String {
    match read_error_json_body(body) {
        ErrorJsonBody::Parsed(parsed) => {
            let mut safe = redact_prompts_with_flag(&parsed, false);
            crate::scrub_upstream_value(&mut safe);
            truncate_json_for_log(&safe, MAX_DEBUG_BODY_BYTES)
        }
        ErrorJsonBody::Unreadable(marker) => marker,
        ErrorJsonBody::NotJson => {
            let scrubbed = crate::scrub_upstream_text(body);
            let collapsed = sanitize_upstream_body_with_cap(&scrubbed, MAX_DEBUG_BODY_BYTES);
            // Strip control chars (CR, LF, ANSI escapes) that
            // sanitize_upstream_body_with_cap does NOT remove -- it only
            // HTML-collapses + length-caps. Without this step a
            // malicious/compromised upstream can forge fake log lines up to
            // 4 KB on any text-format subscriber when the operator runs at
            // DEBUG during triage.
            sanitize_capped(&collapsed, MAX_DEBUG_BODY_BYTES)
        }
    }
}

#[cfg(test)]
#[path = "log_safe_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "log_safe_credential_tests.rs"]
mod credential_tests;

#[cfg(test)]
#[path = "log_safe_knob_tests.rs"]
mod knob_tests;

#[cfg(test)]
#[path = "log_safe_excerpt_scrub_tests.rs"]
mod excerpt_scrub_tests;

#[cfg(test)]
#[path = "log_safe_operator_name_tests.rs"]
mod operator_name_tests;
