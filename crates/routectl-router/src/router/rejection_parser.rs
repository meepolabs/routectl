//! Per-dialect rejection parser: reads the carried parse of an upstream
//! rejection and names the closed-table field row it rejected, with the
//! signal tier that attribution earns.
//!
//! An upstream names a field path in free text it controls, so the parser
//! never hands that text onward. A localized path is canonicalized (array
//! indices dropped, the Bedrock Converse request-field bag removed) and
//! compared against the closed field-repair table; only a matching row's own
//! `&'static` entry leaves this module. A path with no row resolves to `None`,
//! exactly like an envelope no arm recognizes.
//!
//! Tiers: a structured field (`error.param`) or a message matching a template
//! grounded on a captured envelope is [`SignalTier::SelfIdentifying`]; any
//! other prose attribution is [`SignalTier::Inferred`] and needs independent
//! confirmation before it acts.
//!
//! Kind is orthogonal to tier: it says whether the upstream refused the field
//! itself or only the value sent in it. Dropping a field whose value was
//! refused also strips every valid value from later requests, so only an
//! [`RejectionKind::UnsupportedField`] may justify a learned drop.
//!
//! For a row that rewrites rather than drops, the parser also reports the
//! accepted value the envelope names. Candidates come ONLY from the template
//! position a grounded arm knows to list replacements (the quoted list after
//! `Input should be `, the quoted token after `Use `, the type the thinking
//! off-switch template says to send), never from a scan of the whole
//! message: an envelope may also echo the value it refused, and that echo can
//! be a member of the set. A candidate counts only when it equals a member of
//! the row's closed accepted set, and only exactly ONE named member fills it;
//! none or several leave it empty, so a rewrite never picks between them.
//!
//! [`effort`] reads the effort value lists: `Supported levels`, the serde
//! variant list, and on openai-responses `Supported values are`, where
//! `error.param == reasoning.effort` localizes onto `output_config.effort`.
//! Any other openai-responses `error.param` localizes only by one of the
//! exact templates that refuse a parameter ([`unsupported_parameter`])
//! naming the same parameter.

use std::fmt;

use routectl_core::capability::SignalTier;
use routectl_core::provider_kind::config as kind;
use routectl_core::wire_check::{EgressKind, WirePath};
use routectl_core::{ParsedErrorBody, is_safe_token, strip_converse_errors_prefix};
use routectl_providers::openai_compat::PARALLEL_TOOL_CALLS_KEY;

use super::field_repair::{
    FieldRepairRow, FieldRepairTable, FieldTransform, INFERENCE_GEO_KEY, RAISED_FIELDS,
};
use super::learn_engine::{EffortRank, SentEffort};
use crate::field_verdict_value::canonical_ceiling;

#[path = "rejection_parser_beta.rs"]
mod beta;
pub(super) use beta::rejected_beta_flags;

#[path = "rejection_parser_effort.rs"]
mod effort;
use effort::{
    ListMembers, effort_segments, is_effort_field, levels_mask, list_members, localize_chat_effort,
    localize_responses, quoted_list, ranked_rejection, responses_effort_field,
    unknown_effort_variant, unsupported_effort_level,
};

/// Statuses a caller-shaped field rejection arrives on. Everything else says
/// nothing about the request envelope.
pub(super) const REJECTION_STATUSES: [u16; 2] = [400, 422];

/// The Anthropic Messages error type a field rejection carries.
const ANTHROPIC_INVALID_REQUEST: &str = "invalid_request_error";

/// The Converse wrapper object that carries model-specific request fields;
/// a Converse rejection may name a field relative to the request root.
pub(super) const CONVERSE_FIELD_BAG: &str = "additionalModelRequestFields";

/// The location-prefix reasons grounded on captured envelopes are this list
/// lead-in and [`LOCATION_UNSUPPORTED_FIELD_REASON`]. A prefix followed by
/// anything else is still a localization, but only an inferred one.
const GROUNDED_VALUE_LIST_PREFIX: &str = "Input should be ";

const QUOTED_NOT_SUPPORTED: &str = " is not supported";
/// Ends on the opening quote of the replacement it names.
const QUOTED_GROUNDED_CONTINUATION: &str = " for this model. Use \"";

/// The thinking off-switch template,
/// `<lead-in><accepted>"<middle><refused>"<close>`, each type token ended by
/// its closing quote. Prose after the close is free.
const THINKING_SWITCH_LEAD_IN: &str =
    "To turn thinking off on this model, send \"thinking\": {\"type\": \"";
const THINKING_SWITCH_MIDDLE: &str = "} instead of {\"type\": \"";
const THINKING_SWITCH_CLOSE: &str = "}.";

/// The serde refusal of a thinking type, exactly as captured on Converse:
/// `<lead-in><refused>`<middle><types>`, each type backtick-quoted. The text
/// after the type list (a parser position) is never read.
const THINKING_VARIANT_LEAD_IN: &str = "Failed to deserialize the JSON body into the target type: \
     Invalid 'thinking': Invalid 'type': unknown variant `";
const THINKING_VARIANT_MIDDLE: &str = ", expected ";

/// The refusal of adaptive thinking by a model without it, exactly as
/// captured first-party, on Bedrock Mantle, Invoke and Converse (behind the
/// model-errors wrapper). The message names no path, so only this exact text
/// localizes.
const BARE_ADAPTIVE_UNSUPPORTED: &str = "adaptive thinking is not supported on this model";

/// A `thinking.type` token the off-switch template may name, and the field
/// path it localizes to.
struct ThinkingType {
    token: &'static str,
    path: &'static str,
}

/// The closed set of thinking types the off-switch template is read for. A
/// token outside it localizes nothing.
static THINKING_TYPES: [ThinkingType; 4] = [
    ThinkingType {
        token: "adaptive",
        path: "thinking.type.adaptive",
    },
    ThinkingType {
        token: "between_tools",
        path: "thinking.type.between_tools",
    },
    ThinkingType {
        token: "disabled",
        path: "thinking.type.disabled",
    },
    ThinkingType {
        token: "enabled",
        path: "thinking.type.enabled",
    },
];

const OPENAI_UNSUPPORTED_PREFIX: &str = "Unsupported parameter: '";
const OPENAI_UNSUPPORTED_SUFFIX: &str = "' is not supported with this model.";
/// OpenAI's older refusal of a parameter, the name ending the message. The
/// wording comes from public reports, not from a capture.
const OPENAI_UNRECOGNIZED_PREFIX: &str = "Unrecognized request argument supplied: ";
/// OpenAI's refusal of a member it does not know, measured on the ChatGPT
/// login: `<lead-in><path>'.`, with `error.param` naming the same path.
const OPENAI_UNKNOWN_PREFIX: &str = "Unknown parameter: '";
const OPENAI_UNKNOWN_SUFFIX: &str = "'.";
/// The openai `error.code` that refuses a named parameter.
pub(super) const OPENAI_UNSUPPORTED_CODE: &str = "unsupported_parameter";

/// The refusals of `parallel_tool_calls` that name it in prose alone, exactly
/// as two public reports quote them. The first quotes the refused value too;
/// it still refuses the field, since `true` is the Chat default.
const PARALLEL_TOOL_CALLS_REFUSALS: [&str; 2] = [
    "feature 'parallel_tool_calls=false' is not currently supported",
    "unprocessable entity: parallel_tool_calls is not supported",
];

/// Bedrock's refusal of a field the model does not take, exactly as captured on
/// Converse: `<lead-in>NAME<middle>NAME<close>`, the middle in either form.
const BEDROCK_FIELD_LEAD_IN: &str = "This model doesn't support the ";
const BEDROCK_FIELD_MIDDLES: [&str; 2] = [" field. Remove ", " field for user messages. Remove "];
const BEDROCK_FIELD_CLOSE: &str = " and try again.";

/// The names that refusal is read for: those with a repair row. Any other stays
/// a refusal nothing localizes, since a located name closes the repairs of an
/// unrecognized one and can undo a config setting of that name.
const BEDROCK_FIELD_NAMES: [&str; 2] = [TEMPERATURE_PATH, SEARCH_RESULT_PATH];

const TEMPERATURE_PATH: &str = "temperature";
/// Converse's block for a search result, as its refusal names it. The path of
/// the row too, so a permanent key: never respell it.
pub(super) const SEARCH_RESULT_PATH: &str = "searchResult";

/// Bedrock's refusal of an output token limit above the model's, exactly as
/// captured on Converse: `<lead-in>N<middle>N<close>`. The message names no
/// path; the limit is read only from these two positions, and both must
/// spell the same canonical nonzero `u32`.
const BEDROCK_CEILING_LEAD_IN: &str =
    "The maximum tokens you requested exceeds the model limit of ";
const BEDROCK_CEILING_MIDDLE: &str = ". Try again with a maximum tokens value that is lower than ";
const BEDROCK_CEILING_CLOSE: &str = ".";
const MAX_TOKENS_PATH: &str = "max_tokens";

/// The two refusals of a temperature outside the accepted range, exactly as
/// captured on the direct Chat lane:
/// `<lead-in>LO, HI<middle><request id>)` and `<lead-in>HI<echo>SENT`.
const TEMPERATURE_RANGE_LEAD_IN: &str =
    "Invalid temperature value, the valid range of temperature is [";
const TEMPERATURE_RANGE_MIDDLE: &str = "] (request_id: ";
const TEMPERATURE_AT_MOST_LEAD_IN: &str = "Expected temperature to be at most ";
const TEMPERATURE_AT_MOST_ECHO: &str = ", received ";

/// The Messages-body refusal of an output token limit above the model's,
/// exactly as captured on anthropic-api and on Bedrock Invoke:
/// `<lead-in>SENT<middle>N<close><model id>`. The model id ends the message
/// and is never read; only a nonempty single token is accepted there.
const MESSAGES_CEILING_LEAD_IN: &str = "max_tokens: ";
const MESSAGES_CEILING_MIDDLE: &str = " > ";
const MESSAGES_CEILING_CLOSE: &str = ", which is the maximum allowed number of output tokens for ";

/// The refusal of an output token limit below the model's minimum, in the one
/// form public user reports quote for the Chat, Responses and Converse lanes:
/// `<lead-in><field><middle>N<echo>SENT<close>`. `<field>` is one of
/// [`OUTPUT_LIMIT_NAMES`] and need not be the name the body used.
const OUTPUT_MINIMUM_LEAD_IN: &str = "Invalid '";
const OUTPUT_MINIMUM_MIDDLE: &str = "': integer below minimum value. Expected a value >= ";
const OUTPUT_MINIMUM_ECHO: &str = ", but got ";
const OUTPUT_MINIMUM_CLOSE: &str = " instead.";

/// The names the output token limit goes by at the root of a request body.
/// They mean one setting, and routectl writes one of them; a Chat body can
/// carry a second one beside it (see [`RejectedWirePath::spelled_in`]).
pub(super) const OUTPUT_LIMIT_NAMES: [&str; 3] = [
    MAX_TOKENS_PATH,
    MAX_COMPLETION_TOKENS_NAME,
    MAX_OUTPUT_TOKENS_NAME,
];
const MAX_COMPLETION_TOKENS_NAME: &str = "max_completion_tokens";
const MAX_OUTPUT_TOKENS_NAME: &str = "max_output_tokens";

/// The refusal of a thinking budget below the model's minimum, in the one form
/// public user reports quote for the Messages API and for Bedrock:
/// `<path><reason>N`, N ending the message.
const THINKING_BUDGET_PATH: &str = "thinking.enabled.budget_tokens";
const THINKING_BUDGET_MINIMUM_REASON: &str = ": Input should be greater than or equal to ";

/// The location-prefix reason that refuses the field itself; every other
/// reason refuses the value.
const LOCATION_UNSUPPORTED_FIELD_REASON: &str = "Extra inputs are not permitted";

/// The Messages refusal of the region field for an account whatever its value,
/// as captured. A refusal of one value is worded otherwise and is not known.
const INFERENCE_GEO_UNSUPPORTED: &str =
    "inference_geo is not supported for this organization type.";

/// What the upstream refused at the named path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RejectionKind {
    /// The field is not accepted at all on this lane.
    UnsupportedField,
    /// The field is accepted; the value sent in it is not.
    InvalidValue,
}

/// The value a rejection names for its row's field.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum RejectionValue {
    /// A member of the row's closed accepted set.
    Shape(&'static str),
    /// The highest token limit the upstream accepts for the field.
    Ceiling(u32),
    /// The lowest token limit or thinking budget the upstream accepts for the
    /// field.
    Minimum(u32),
    /// The effort levels the upstream listed as accepted, as a rank bitmask
    /// (bit `i` for member `i` of the effort rank); never empty, and never
    /// holding the level the ranked row's refusal was sent.
    Levels(u8),
    /// The temperatures the upstream accepts.
    Temperature(TemperatureRefusal),
}

/// A temperature bound a refusal names, in thousandths: a plain decimal from 0
/// to 2 with at most three decimals.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct TemperatureBound(u16);

impl TemperatureBound {
    const HIGHEST: Self = Self(2000);

    fn parse(text: &str) -> Option<Self> {
        let (whole, fraction) = text.split_once('.').unwrap_or((text, "0"));
        if whole.len() != 1 || !is_index(whole) || !is_index(fraction) || fraction.len() > 3 {
            return None;
        }
        let bound = Self(format!("{whole}{fraction:0<3}").parse().ok()?);
        (bound <= Self::HIGHEST).then_some(bound)
    }

    /// The bound as a request sends it. Dividing the exact thousandths gives
    /// the float its decimal parses to, so it serializes as that decimal.
    pub(super) fn value(self) -> f64 {
        f64::from(self.0) / 1000.0
    }
}

/// What a refusal of a temperature out of range says.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum TemperatureRefusal {
    Range {
        low: TemperatureBound,
        high: TemperatureBound,
    },
    /// Names the highest accepted temperature and repeats the one received.
    AtMost {
        high: TemperatureBound,
        received: f64,
    },
}

impl TemperatureRefusal {
    /// The accepted temperature nearest to `sent`, the one the request
    /// carried. `None` when the refusal does not answer that request: it
    /// accepts `sent` or repeats another value.
    pub(super) fn nearest(self, sent: Option<f64>) -> Option<TemperatureBound> {
        let sent = sent?;
        match self {
            Self::Range { high, .. } if sent > high.value() => Some(high),
            Self::Range { low, .. } if sent < low.value() => Some(low),
            Self::AtMost { high, received } if received == sent && sent > high.value() => {
                Some(high)
            }
            Self::Range { .. } | Self::AtMost { .. } => None,
        }
    }
}

/// The token limit a refusal says the request sent, for a template that
/// repeats it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EchoedLimit {
    Sent(u32),
    /// The refusal repeats something no request of ours can have sent, or
    /// contradicts itself, so it describes no body of ours.
    Unusable,
}

/// A rejection attributed to one closed-table row.
///
/// Holds no upstream bytes: `row` is the table's own entry, and a `Shape`
/// value is a member of that row's closed accepted set.
#[derive(Clone, Copy, Debug)]
pub(super) struct NamedRejection {
    pub(super) row: &'static FieldRepairRow,
    pub(super) tier: SignalTier,
    pub(super) kind: RejectionKind,
    pub(super) value: Option<RejectionValue>,
    /// The token limit the refusal says the request sent, when its template
    /// repeats it.
    pub(super) echoed_limit: Option<EchoedLimit>,
}

/// Name the closed-table row a rejection rejected, or `None` when the kind
/// has no parser, the row is outside the view of `egress`'s lane, the status
/// cannot carry a field rejection, the body did not parse, no arm localizes a
/// path, or the path has no row. A path ending in an array index names one
/// element, not the field a row describes, so it has no row either.
/// Nor is a row named whose surface this kind of rejection does not repair;
/// [`rejected_wire_path`] still locates the path.
///
/// A refusal of the effort field names the row of the level `sent`, the one
/// the refused attempt's egress body carried, never a level read from the
/// envelope; see [`effort::ranked_rejection`] for when it names none.
pub(super) fn parse_rejection(
    table: FieldRepairTable,
    provider_kind: &str,
    egress: Option<EgressKind>,
    status: u16,
    parsed: Option<&ParsedErrorBody>,
    sent: SentEffort,
) -> Option<NamedRejection> {
    let localized = localize(provider_kind, egress, status, parsed?)?;
    if localized.ends_in_index {
        return None;
    }
    let table = table.for_lane(provider_kind, egress);
    if localized.is_effort {
        return ranked_rejection(table, &localized, sent);
    }
    let row = resolve(table, &localized.segments)
        .filter(|row| row.surface.is_repaired_on(localized.kind))
        .or_else(|| raised_row(&localized))?;
    Some(NamedRejection {
        row,
        tier: localized.tier,
        kind: localized.kind,
        value: named_value(row, &localized),
        echoed_limit: localized.echoed_limit(),
    })
}

/// The value `localized` names for `row`, in the slot `row`'s transform
/// declares: a shape only for a rewrite row, a token limit only for a
/// ceiling row, a temperature range only for a drop row.
fn named_value(row: &FieldRepairRow, localized: &LocalizedPath<'_>) -> Option<RejectionValue> {
    match row.transform {
        FieldTransform::Ceiling | FieldTransform::Raise => localized.limit,
        FieldTransform::Rewrite { .. } => {
            named_accepted(row, &localized.replacements).map(RejectionValue::Shape)
        }
        FieldTransform::Drop => localized.temperature().map(RejectionValue::Temperature),
        FieldTransform::RankedRewrite { .. } => None,
    }
}

/// Where a rejection says the refused field sits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RejectedWirePath {
    /// The location in the request body as the upstream named it, array
    /// indices kept, sanitized for logging.
    pub(super) wire: WirePath,
    /// The same location unmasked, one segment per key or index, to look up
    /// in a wire body.
    pub(super) locator: RawPath,
    /// The canonical field path, unmasked: indices dropped and, on Bedrock,
    /// the Converse field bag removed -- the shape a closed-table row path
    /// has, so a repair record can be matched against it.
    pub(super) field: RawPath,
    /// Whether the reason refuses something the request carried at the
    /// location: a value outside a listed set, an extra input, an unsupported
    /// parameter. Only a grounded template earns it; any other reason may
    /// name the location because it is missing.
    pub(super) presupposes_presence: bool,
    /// Whether the path may be laid to one of routectl's declared edits. On
    /// openai-responses only the effort field may: a refusal of any other
    /// parameter there never undoes or warns about an operator edit, and is
    /// left to the learners, which act only on a member the client sent.
    pub(super) may_name_an_edit: bool,
    /// Whether the rejection refuses the value of the output token limit in a
    /// template repeating it. Such a template may use another of
    /// [`OUTPUT_LIMIT_NAMES`] than the body did.
    is_output_limit_value: bool,
    /// Whether the refused limit is a second one the body carries beside the
    /// output limit routectl wrote; set by [`Self::spelled_in`].
    pub(super) is_second_limit: bool,
    /// The number the refusal repeats as the value it refused.
    echoed: Option<serde_json::Number>,
}

impl RejectedWirePath {
    /// This path as `sent`, the body that went out on an `egress` lane, spells
    /// it. A refusal of the output limit may use another of
    /// [`OUTPUT_LIMIT_NAMES`] than the body did, so it is read at the name that
    /// egress writes the limit under, unless the body carries the very name the
    /// refusal used beside it, holding the number the refusal repeats: then the
    /// refusal is about that second setting.
    /// Any other path is unchanged.
    pub(super) fn spelled_in(self, egress: EgressKind, sent: Option<&serde_json::Value>) -> Self {
        if !self.is_output_limit_value {
            return self;
        }
        let carries = |name: &str| sent.is_some_and(|body| body.get(name).is_some());
        let written = match egress {
            EgressKind::OpenaiResponses | EgressKind::OpenaiResponsesMantle => {
                MAX_OUTPUT_TOKENS_NAME
            }
            EgressKind::OpenaiCompat | EgressKind::OpenaiCompatMantle
                if !carries(MAX_TOKENS_PATH) && carries(MAX_COMPLETION_TOKENS_NAME) =>
            {
                MAX_COMPLETION_TOKENS_NAME
            }
            _ => MAX_TOKENS_PATH,
        };
        let is_second_limit = self
            .locator
            .segments()
            .next()
            .is_some_and(|named| named != written && self.is_echo_of(sent, named));
        if is_second_limit {
            return Self {
                is_second_limit,
                ..self
            };
        }
        Self {
            wire: WirePath::root().child(written),
            locator: RawPath::new([written]),
            ..self
        }
    }

    /// Whether `sent` holds, under `name`, the number the refusal repeats.
    fn is_echo_of(&self, sent: Option<&serde_json::Value>, name: &str) -> bool {
        sent.and_then(|body| body.get(name)?.as_number())
            .zip(self.echoed.as_ref())
            .is_some_and(|(held, echoed)| same_number(held, echoed))
    }
}

/// Whether two JSON numbers are the same number, `5` and `5.0` included. From
/// 2^53 on a float no longer tells neighboring integers apart, so there an
/// integer never equals a float. Decimals that read as the same float are equal.
fn same_number(a: &serde_json::Number, b: &serde_json::Number) -> bool {
    const EXACT_END: f64 = 9_007_199_254_740_992.0;
    a == b
        || a.as_f64()
            .zip(b.as_f64())
            .is_some_and(|(a, b)| a == b && a.abs() < EXACT_END)
}

/// Path segments exactly as a rejection named them, for lookups and joins
/// only. A key may be client data, so `Debug` prints the segment count and
/// nothing else, and the segments never reach a rendered surface.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct RawPath(Vec<String>);

impl RawPath {
    pub(super) fn new<'s>(segments: impl IntoIterator<Item = &'s str>) -> Self {
        Self(segments.into_iter().map(str::to_owned).collect())
    }

    /// A path of `segments`, for tests that drive a resolved path directly.
    #[cfg(test)]
    pub(super) fn for_tests(segments: &[&str]) -> Self {
        Self::new(segments.iter().copied())
    }

    pub(super) fn as_slice(&self) -> &[String] {
        &self.0
    }

    pub(super) fn segments(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }

    /// The index of the tool this path names or leads into.
    pub(super) fn tool_index(&self) -> Option<usize> {
        match self.as_slice() {
            [tools, index, ..] if tools == "tools" => index.parse().ok(),
            _ => None,
        }
    }

    /// This path, one that names a tool, with that tool at `index`.
    pub(super) fn with_tool_index(&self, index: usize) -> Self {
        let mut segments = self.0.clone();
        if let Some(at) = segments.get_mut(1) {
            *at = index.to_string();
        }
        Self(segments)
    }

    /// This path as a masked pointer.
    pub(super) fn to_wire(&self) -> WirePath {
        rendered(self.segments())
    }
}

impl fmt::Debug for RawPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RawPath({} segments)", self.0.len())
    }
}

/// The path a rejection names, whether or not the closed table has a row for
/// it. Reads only; `None` exactly when [`parse_rejection`] could not localize
/// the rejection either.
pub(super) fn rejected_wire_path(
    provider_kind: &str,
    egress: Option<EgressKind>,
    status: u16,
    parsed: Option<&ParsedErrorBody>,
) -> Option<RejectedWirePath> {
    let localized = localize(provider_kind, egress, status, parsed?)?;
    let raw_segments: Vec<&str> = localized.raw.split('.').flat_map(split_brackets).collect();
    let may_name_an_edit = provider_kind != kind::OPENAI_RESPONSES || localized.is_effort;
    Some(RejectedWirePath {
        may_name_an_edit,
        is_second_limit: false,
        echoed: localized
            .echoed
            .and_then(|echoed| serde_json::from_str(echoed).ok()),
        is_output_limit_value: localized.echoed.is_some()
            && localized.segments == [MAX_TOKENS_PATH],
        wire: rendered(raw_segments.iter().copied()),
        locator: RawPath::new(raw_segments.iter().copied()),
        field: RawPath::new(localized.segments.iter().copied()),
        presupposes_presence: localized.presupposes_presence,
    })
}

/// The path `error.param` names, as strictly read as any other, whatever the
/// message says about it: enough to find a config value there, never to say what
/// was refused.
pub(super) fn error_param_path(provider_kind: &str, parsed: &ParsedErrorBody) -> Option<RawPath> {
    let param = parsed.error_param()?;
    canonical_segments(Dialect::of_kind(provider_kind)?, param)?;
    Some(RawPath::new(param.split('.').flat_map(split_brackets)))
}

/// The field a rejection or a closed-table row names, with a value segment
/// folded away (`thinking.type.<token>` -> `thinking.type`, a ranked row's
/// `output_config.effort.<level>` -> `output_config.effort`), so a refused
/// rewrite of a field compares equal to the field it rewrote, and with the
/// [`OUTPUT_LIMIT_NAMES`] read as one. Segments are canonical names only;
/// `Debug` prints their count.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct FieldIdentity(Vec<String>);

impl FieldIdentity {
    pub(super) fn folded<'s>(segments: impl IntoIterator<Item = &'s str>) -> Self {
        let mut segments: Vec<String> = segments.into_iter().map(str::to_owned).collect();
        let thinking_type =
            segments.len() == 3 && segments[0] == "thinking" && segments[1] == "type";
        if thinking_type || effort::is_ranked_row_path(&segments) {
            segments.pop();
        }
        if let [name] = segments.as_mut_slice()
            && OUTPUT_LIMIT_NAMES.contains(&name.as_str())
        {
            MAX_TOKENS_PATH.clone_into(name);
        }
        Self(segments)
    }

    /// The identity of a client member at exactly `segments`: a member is not
    /// modeled, so its name never stands for another field's.
    pub(super) fn of_member<'s>(segments: impl IntoIterator<Item = &'s str>) -> Self {
        Self(segments.into_iter().map(str::to_owned).collect())
    }

    pub(super) fn of_row(row: &FieldRepairRow) -> Self {
        Self::folded(row.path.split('.'))
    }

    pub(super) fn segments(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }

    /// The top-level member the field is or lies in.
    pub(super) fn root(&self) -> Option<&str> {
        self.0.first().map(String::as_str)
    }
}

/// A rejected path on one lane, for telling whether a repair record is about
/// the same field.
pub(super) struct NamedField<'p> {
    path: &'p RawPath,
    is_effort: bool,
}

impl<'p> NamedField<'p> {
    pub(super) fn on(egress: EgressKind, path: &'p RawPath) -> Self {
        let is_chat = matches!(
            egress,
            EgressKind::OpenaiCompat | EgressKind::OpenaiCompatMantle
        );
        let segments: Vec<&str> = path.segments().collect();
        Self {
            path,
            is_effort: is_chat && is_effort_field(Dialect::OpenAi, &segments),
        }
    }

    /// Whether a repair recorded at the dotted path `repaired` changed this
    /// field, compared by identity.
    pub(super) fn is_repaired_at(&self, repaired: &str) -> bool {
        let repaired = FieldIdentity::folded(repaired.split('.'));
        repaired == FieldIdentity::folded(self.path.segments())
            || (self.is_effort && repaired == FieldIdentity::folded(effort_segments()))
    }
}

impl fmt::Debug for FieldIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FieldIdentity({} segments)", self.0.len())
    }
}

/// A localized rejection's field identity and the tier its attribution earns,
/// whether or not the closed table has a row for the field.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct LocalizedField {
    pub(super) identity: FieldIdentity,
    /// The same field as a member of the body, by the name the rejection used.
    pub(super) member: FieldIdentity,
    pub(super) tier: SignalTier,
    /// The token limit the refusal says the request sent, when its template
    /// repeats it.
    pub(super) echoed_limit: Option<EchoedLimit>,
    /// What the refusal says about the temperature sent, when it is one of a
    /// temperature out of range.
    pub(super) temperature: Option<TemperatureRefusal>,
}

/// The field a rejection names and its tier. Reads only; `None` exactly when
/// [`rejected_wire_path`] is.
pub(super) fn localized_field(
    provider_kind: &str,
    egress: Option<EgressKind>,
    status: u16,
    parsed: Option<&ParsedErrorBody>,
) -> Option<LocalizedField> {
    let localized = localize(provider_kind, egress, status, parsed?)?;
    Some(LocalizedField {
        identity: localized.identity(),
        member: FieldIdentity::of_member(localized.segments.iter().copied()),
        tier: localized.tier,
        echoed_limit: localized.echoed_limit(),
        temperature: localized.temperature(),
    })
}

/// The effort level a rejection states the model does not support, read only
/// from the exact `Supported levels` refusal; `None` for every other refusal
/// of an effort, which may hold only beside what else the request sent.
pub(super) fn level_the_model_refuses(
    provider_kind: &str,
    status: u16,
    parsed: Option<&ParsedErrorBody>,
) -> Option<EffortRank> {
    if !REJECTION_STATUSES.contains(&status) {
        return None;
    }
    let message = match Dialect::of_kind(provider_kind)? {
        Dialect::AnthropicApi => anthropic_message(parsed?)?,
        Dialect::Bedrock => strip_converse_errors_prefix(bedrock_message(parsed?)?),
        Dialect::OpenAi | Dialect::OpenAiResponses => return None,
    };
    EffortRank::of_token(unsupported_effort_level(message)?.echoed?)
}

/// The canonical path of a member a rejection refuses outright, whatever the
/// member, or `None` unless every condition holds: a grounded template that
/// refuses the member itself (the location-prefix `Extra inputs are not
/// permitted`, the exact refusal of the region field, the openai
/// unsupported-parameter code or template), a
/// self-identifying attribution, and a path naming a member rather than an
/// array element. Inferred prose and a refused value name nothing here.
///
/// The returned path holds only canonical name segments, so a caller can key
/// on it without reading upstream text again.
pub(super) fn refused_member(
    provider_kind: &str,
    egress: Option<EgressKind>,
    status: u16,
    parsed: Option<&ParsedErrorBody>,
) -> Option<RawPath> {
    member_refused_by(&localize(provider_kind, egress, status, parsed?)?)
}

/// The path of the member `localized` refuses outright, under the conditions
/// [`refused_member`] states.
fn member_refused_by(localized: &LocalizedPath<'_>) -> Option<RawPath> {
    let grounded = localized.extra_member
        && localized.tier == SignalTier::SelfIdentifying
        && localized.kind == RejectionKind::UnsupportedField
        && !localized.ends_in_index;
    grounded.then(|| RawPath::new(localized.segments.iter().copied()))
}

/// One raw dotted segment split into its name and trailing bracket indices
/// (`tools[0]` -> `tools`, `0`), empty names dropped. Only called on a path
/// [`canonical_segments`] accepted, so every bracket holds an index.
fn split_brackets(segment: &str) -> impl Iterator<Item = &str> {
    let (name, brackets) = segment.split_once('[').unwrap_or((segment, ""));
    std::iter::once(name)
        .chain(
            brackets
                .split('[')
                .filter_map(|bracket| bracket.strip_suffix(']')),
        )
        .filter(|name| !name.is_empty())
}

/// The masked pointer of a location named by raw `segments`.
fn rendered<'s>(segments: impl IntoIterator<Item = &'s str>) -> WirePath {
    segments.into_iter().fold(WirePath::root(), push_raw_name)
}

fn push_raw_name(path: WirePath, name: &str) -> WirePath {
    match name.parse::<usize>() {
        Ok(index) if is_index(name) => path.index(index),
        _ => path.child(name),
    }
}

/// The one member of `row`'s closed accepted set among `replacements`, or
/// `None` for a row that does not rewrite, replacements naming no member, and
/// replacements naming several.
fn named_accepted(row: &FieldRepairRow, replacements: &[&str]) -> Option<&'static str> {
    let FieldTransform::Rewrite { accepted } = row.transform else {
        return None;
    };
    let mut named = replacements
        .iter()
        .filter_map(|token| accepted.iter().copied().find(|member| member == token));
    let first = named.next()?;
    named.all(|other| other == first).then_some(first)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dialect {
    AnthropicApi,
    Bedrock,
    OpenAi,
    /// The OpenAI envelope, naming the effort level in the Responses
    /// spelling `reasoning.effort`.
    OpenAiResponses,
}

impl Dialect {
    fn of_kind(provider_kind: &str) -> Option<Self> {
        match provider_kind {
            kind::ANTHROPIC_API => Some(Self::AnthropicApi),
            kind::BEDROCK => Some(Self::Bedrock),
            kind::OPENAI_COMPAT => Some(Self::OpenAi),
            kind::OPENAI_RESPONSES => Some(Self::OpenAiResponses),
            _ => None,
        }
    }
}

/// A path an arm lifted from the envelope, already canonicalized. Private:
/// the segments borrow upstream text and never leave this module.
#[derive(Clone, Debug)]
struct LocalizedPath<'a> {
    /// The path as the envelope spelled it, already accepted by
    /// [`canonical_segments`].
    raw: &'a str,
    segments: Vec<&'a str>,
    ends_in_index: bool,
    tier: SignalTier,
    kind: RejectionKind,
    presupposes_presence: bool,
    /// The tokens the envelope's template names as replacements.
    replacements: Vec<&'a str>,
    /// The token limit, thinking budget or temperatures the envelope's template
    /// names as accepted.
    limit: Option<RejectionValue>,
    /// The refused value the envelope's template echoes. A template echoing a
    /// token limit it names no accepted one for contradicts itself.
    echoed: Option<&'a str>,
    /// Whether the path is the effort field, however the lane's body spells it.
    is_effort: bool,
    /// The effort levels among `replacements`, as a [`effort::levels_mask`]; `0`
    /// unless the path is the effort field.
    levels: u8,
    extra_member: bool,
}

impl LocalizedPath<'_> {
    fn identity(&self) -> FieldIdentity {
        if self.is_effort {
            FieldIdentity::folded(effort_segments())
        } else {
            FieldIdentity::folded(self.segments.iter().copied())
        }
    }

    const fn temperature(&self) -> Option<TemperatureRefusal> {
        match self.limit {
            Some(RejectionValue::Temperature(refusal)) => Some(refusal),
            _ => None,
        }
    }

    /// The token limit the envelope says was sent: the number its template
    /// echoes. An effort refusal echoes a level, never a limit.
    fn echoed_limit(&self) -> Option<EchoedLimit> {
        let echoed = self.echoed.filter(|_| !self.is_effort)?;
        Some(
            self.limit
                .and_then(|_| sent_limit(echoed))
                .map_or(EchoedLimit::Unusable, EchoedLimit::Sent),
        )
    }
}

/// A token limit a request can send, from its canonical decimal: zero too,
/// which no upstream accepts but a client may send.
fn sent_limit(digits: &str) -> Option<u32> {
    if digits == "0" {
        Some(0)
    } else {
        canonical_ceiling(digits)
    }
}

/// One arm's reading of an envelope: the raw path and what it says about it.
#[derive(Clone, Debug)]
struct Attribution<'a> {
    path: &'a str,
    tier: SignalTier,
    kind: RejectionKind,
    /// The reason refuses something sent at `path`, so cannot be a report
    /// that `path` is missing.
    presupposes_presence: bool,
    replacements: Vec<&'a str>,
    limit: Option<RejectionValue>,
    echoed: Option<&'a str>,
    /// The reason is a grounded template refusing the member at `path`
    /// itself: `Extra inputs are not permitted`, the exact refusal of the
    /// region field, or the openai unsupported-parameter code or template.
    extra_member: bool,
}

fn localize<'a>(
    provider_kind: &str,
    egress: Option<EgressKind>,
    status: u16,
    parsed: &'a ParsedErrorBody,
) -> Option<LocalizedPath<'a>> {
    if !REJECTION_STATUSES.contains(&status) {
        return None;
    }
    let dialect = Dialect::of_kind(provider_kind)?;
    let attribution = match dialect {
        Dialect::AnthropicApi => {
            let message = anthropic_message(parsed)?;
            thinking_budget_minimum(egress, message)
                .or_else(|| unsupported_region(message))
                .or_else(|| localize_message(message))
        }
        Dialect::Bedrock => {
            let message = strip_converse_errors_prefix(bedrock_message(parsed)?);
            output_minimum(egress, message)
                .or_else(|| thinking_budget_minimum(egress, message))
                .or_else(|| localize_bedrock(message))
        }
        Dialect::OpenAi => refused_parallel_tool_calls(egress, parsed)
            .or_else(|| openai_output_minimum(egress, parsed))
            .or_else(|| temperature_out_of_range(egress, parsed))
            .or_else(|| localize_chat_effort(parsed))
            .or_else(|| localize_openai(parsed)),
        Dialect::OpenAiResponses => {
            openai_output_minimum(egress, parsed).or_else(|| localize_responses(parsed))
        }
    }?;
    let mut segments = canonical_segments(dialect, attribution.path)?;
    if let [name] = segments.as_mut_slice()
        && attribution.echoed.is_some()
        && OUTPUT_LIMIT_NAMES.contains(name)
    {
        *name = MAX_TOKENS_PATH;
    }
    let is_effort = is_effort_field(dialect, &segments);
    let levels = if is_effort {
        levels_mask(&attribution.replacements)
    } else {
        0
    };
    Some(LocalizedPath {
        raw: attribution.path,
        segments,
        ends_in_index: ends_in_index(attribution.path),
        tier: attribution.tier,
        kind: attribution.kind,
        presupposes_presence: attribution.presupposes_presence,
        replacements: attribution.replacements,
        limit: attribution.limit,
        echoed: attribution.echoed,
        is_effort,
        levels,
        extra_member: attribution.extra_member,
    })
}

fn anthropic_message(parsed: &ParsedErrorBody) -> Option<&str> {
    (parsed.error_type()? == ANTHROPIC_INVALID_REQUEST)
        .then(|| parsed.error_message())
        .flatten()
}

/// [`INFERENCE_GEO_UNSUPPORTED`], verbatim.
fn unsupported_region(message: &str) -> Option<Attribution<'static>> {
    (message == INFERENCE_GEO_UNSUPPORTED).then(|| Attribution {
        path: INFERENCE_GEO_KEY,
        tier: SignalTier::SelfIdentifying,
        kind: RejectionKind::UnsupportedField,
        presupposes_presence: true,
        replacements: Vec::new(),
        limit: None,
        echoed: None,
        extra_member: true,
    })
}

/// bedrock-runtime returns the flat `{"message": ...}` shape, not the
/// `{"error": {...}}` envelope.
fn bedrock_message(parsed: &ParsedErrorBody) -> Option<&str> {
    parsed.value().get("message")?.as_str()
}

/// The Bedrock-only templates first, then the shared Anthropic arms.
fn localize_bedrock(message: &str) -> Option<Attribution<'_>> {
    unsupported_bedrock_field(message)
        .or_else(|| output_ceiling(message))
        .or_else(|| unknown_thinking_variant(message))
        .or_else(|| unknown_effort_variant(message))
        .or_else(|| localize_message(message))
}

/// `This model doesn't support the NAME field[ for user messages]. Remove NAME
/// and try again.`, the whole message, for one of [`BEDROCK_FIELD_NAMES`].
fn unsupported_bedrock_field(message: &str) -> Option<Attribution<'static>> {
    let named = message
        .strip_prefix(BEDROCK_FIELD_LEAD_IN)?
        .strip_suffix(BEDROCK_FIELD_CLOSE)?;
    let (refused, removed) = BEDROCK_FIELD_MIDDLES
        .iter()
        .find_map(|middle| named.split_once(middle))?;
    let path = BEDROCK_FIELD_NAMES
        .into_iter()
        .find(|name| *name == refused && *name == removed)?;
    Some(Attribution {
        path,
        tier: SignalTier::SelfIdentifying,
        kind: RejectionKind::UnsupportedField,
        presupposes_presence: true,
        replacements: Vec::new(),
        limit: None,
        echoed: None,
        extra_member: false,
    })
}

/// `The maximum tokens you requested exceeds the model limit of N. Try again
/// with a maximum tokens value that is lower than N.`, verbatim, both copies
/// of N agreeing. Whether N is below the value sent is the repair's check:
/// the parser never sees the request.
fn output_ceiling(message: &str) -> Option<Attribution<'static>> {
    let rest = message.strip_prefix(BEDROCK_CEILING_LEAD_IN)?;
    let (first, rest) = rest.split_once(BEDROCK_CEILING_MIDDLE)?;
    let second = rest.strip_suffix(BEDROCK_CEILING_CLOSE)?;
    let ceiling = canonical_ceiling(first)?;
    (canonical_ceiling(second)? == ceiling).then(|| Attribution {
        path: MAX_TOKENS_PATH,
        tier: SignalTier::SelfIdentifying,
        kind: RejectionKind::InvalidValue,
        presupposes_presence: true,
        replacements: Vec::new(),
        limit: Some(RejectionValue::Ceiling(ceiling)),
        echoed: None,
        extra_member: false,
    })
}

/// `max_tokens: SENT > N, which is the maximum allowed number of output
/// tokens for <model>`, verbatim, both numbers canonical and N below SENT.
/// Unlike the Converse template this one echoes the value sent, so the
/// template itself must not contradict the refusal it states. Whether the
/// echo is the value the request sent is the repair's check.
fn messages_output_ceiling(message: &str) -> Option<Attribution<'_>> {
    let rest = message.strip_prefix(MESSAGES_CEILING_LEAD_IN)?;
    let (sent, rest) = rest.split_once(MESSAGES_CEILING_MIDDLE)?;
    let (limit, model) = rest.split_once(MESSAGES_CEILING_CLOSE)?;
    let single_token = !model.is_empty() && !model.contains(char::is_whitespace);
    let ceiling = canonical_ceiling(limit)?;
    (single_token && ceiling < canonical_ceiling(sent)?).then(|| Attribution {
        path: MAX_TOKENS_PATH,
        tier: SignalTier::SelfIdentifying,
        kind: RejectionKind::InvalidValue,
        presupposes_presence: true,
        replacements: Vec::new(),
        limit: Some(RejectionValue::Ceiling(ceiling)),
        echoed: Some(sent),
        extra_member: false,
    })
}

/// `Invalid '<field>': integer below minimum value. Expected a value >= N,
/// but got SENT instead.`, the whole message, on the lanes reports show it
/// on. The minimum is read only when both
/// numbers are plain and N is above SENT; any other reading of the form names
/// none. Whether SENT is the value the request sent is the repair's check.
fn output_minimum(egress: Option<EgressKind>, message: &str) -> Option<Attribution<'_>> {
    let is_read_on = matches!(
        egress,
        Some(EgressKind::OpenaiCompat | EgressKind::OpenaiResponses | EgressKind::BedrockConverse)
    );
    let (field, rest) = message
        .strip_prefix(OUTPUT_MINIMUM_LEAD_IN)?
        .split_once(OUTPUT_MINIMUM_MIDDLE)?;
    let (minimum, sent) = rest
        .strip_suffix(OUTPUT_MINIMUM_CLOSE)?
        .split_once(OUTPUT_MINIMUM_ECHO)?;
    if !is_read_on || !OUTPUT_LIMIT_NAMES.contains(&field) {
        return None;
    }
    let limit = canonical_ceiling(minimum)
        .zip(sent_limit(sent))
        .filter(|(minimum, sent)| minimum > sent)
        .map(|(minimum, _)| RejectionValue::Minimum(minimum));
    Some(Attribution {
        path: field,
        tier: SignalTier::SelfIdentifying,
        kind: RejectionKind::InvalidValue,
        presupposes_presence: true,
        replacements: Vec::new(),
        limit,
        echoed: Some(sent),
        extra_member: false,
    })
}

/// [`output_minimum`] in the openai envelope, unless `error.param` says
/// anything but one of the limit's names: only a missing or null one is silent.
fn openai_output_minimum(
    egress: Option<EgressKind>,
    parsed: &ParsedErrorBody,
) -> Option<Attribution<'_>> {
    let is_limit = |param: &serde_json::Value| {
        param.is_null()
            || param
                .as_str()
                .is_some_and(|name| OUTPUT_LIMIT_NAMES.contains(&name))
    };
    let param = parsed.value().pointer("/error/param");
    output_minimum(egress, parsed.error_message()?).filter(|_| param.is_none_or(is_limit))
}

/// Either refusal of a temperature out of range, the whole message, on the
/// direct Chat egress alone, unless `error.param` says anything but
/// `temperature`: only a missing or null one is silent. A message with other
/// numbers than a form admits is not that form and is left to
/// [`localize_openai`], like any other refusal. Whether the range excludes the
/// value sent is the repair's check.
fn temperature_out_of_range(
    egress: Option<EgressKind>,
    parsed: &ParsedErrorBody,
) -> Option<Attribution<'static>> {
    if egress != Some(EgressKind::OpenaiCompat) {
        return None;
    }
    let message = parsed.error_message()?;
    let refusal = temperature_range(message).or_else(|| temperature_at_most(message))?;
    let param = parsed.value().pointer("/error/param");
    param
        .is_none_or(|param| param.is_null() || param.as_str() == Some(TEMPERATURE_PATH))
        .then(|| Attribution {
            path: TEMPERATURE_PATH,
            tier: SignalTier::SelfIdentifying,
            kind: RejectionKind::InvalidValue,
            presupposes_presence: true,
            replacements: Vec::new(),
            limit: Some(RejectionValue::Temperature(refusal)),
            echoed: None,
            extra_member: false,
        })
}

/// `Invalid temperature value, the valid range of temperature is [LO, HI]
/// (request_id: ID)`, the ID one bounded token of name characters.
fn temperature_range(message: &str) -> Option<TemperatureRefusal> {
    let (bounds, id) = message
        .strip_prefix(TEMPERATURE_RANGE_LEAD_IN)?
        .split_once(TEMPERATURE_RANGE_MIDDLE)?;
    let id = id.strip_suffix(')')?;
    let (low, high) = bounds.split_once(", ")?;
    let (low, high) = (
        TemperatureBound::parse(low)?,
        TemperatureBound::parse(high)?,
    );
    (is_safe_token(id) && is_name(id) && low <= high)
        .then_some(TemperatureRefusal::Range { low, high })
}

/// `Expected temperature to be at most HI, received SENT`.
fn temperature_at_most(message: &str) -> Option<TemperatureRefusal> {
    let (high, received) = message
        .strip_prefix(TEMPERATURE_AT_MOST_LEAD_IN)?
        .split_once(TEMPERATURE_AT_MOST_ECHO)?;
    Some(TemperatureRefusal::AtMost {
        high: TemperatureBound::parse(high)?,
        received: plain_decimal(received)?,
    })
}

/// A number in plain decimal digits, with no sign, exponent or leading zero.
fn plain_decimal(text: &str) -> Option<f64> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, "0"));
    let is_plain = is_safe_token(text)
        && is_index(whole)
        && is_index(fraction)
        && (whole.len() == 1 || !whole.starts_with('0'));
    is_plain.then(|| text.parse().ok()).flatten()
}

fn localize_message(message: &str) -> Option<Attribution<'_>> {
    quoted_not_supported(message)
        .or_else(|| bare_adaptive_unsupported(message))
        .or_else(|| thinking_off_switch(message))
        .or_else(|| messages_output_ceiling(message))
        .or_else(|| unsupported_effort_level(message))
        .or_else(|| location_prefix(message))
}

/// `"a.b" is not supported for this model. Use "x.y" ...`
fn quoted_not_supported(message: &str) -> Option<Attribution<'_>> {
    let (path, tail) = message.strip_prefix('"')?.split_once('"')?;
    let continuation = tail.strip_prefix(QUOTED_NOT_SUPPORTED)?;
    let replacement = continuation
        .strip_prefix(QUOTED_GROUNDED_CONTINUATION)
        .map(|after| after.split_once('"').map(|(token, _)| token));
    let tier = if replacement.is_some() {
        SignalTier::SelfIdentifying
    } else {
        SignalTier::Inferred
    };
    Some(Attribution {
        path,
        tier,
        kind: RejectionKind::UnsupportedField,
        presupposes_presence: replacement.is_some(),
        replacements: replacement.flatten().into_iter().collect(),
        limit: None,
        echoed: None,
        extra_member: false,
    })
}

/// `adaptive thinking is not supported on this model`, verbatim: refuses
/// type adaptive and names `enabled`, the adaptive row's one accepted type.
fn bare_adaptive_unsupported(message: &str) -> Option<Attribution<'static>> {
    if message != BARE_ADAPTIVE_UNSUPPORTED {
        return None;
    }
    Some(Attribution {
        path: thinking_type("adaptive")?.path,
        tier: SignalTier::SelfIdentifying,
        kind: RejectionKind::UnsupportedField,
        presupposes_presence: true,
        replacements: vec![thinking_type("enabled")?.path],
        limit: None,
        echoed: None,
        extra_member: false,
    })
}

/// `To turn thinking off on this model, send "thinking": {"type": "<A>"}
/// instead of {"type": "<B>"}.` refuses type B and names type A. Both must be
/// in [`THINKING_TYPES`]; the attribution carries only that table's entries.
fn thinking_off_switch(message: &str) -> Option<Attribution<'static>> {
    let rest = message.strip_prefix(THINKING_SWITCH_LEAD_IN)?;
    let (accepted, rest) = rest.split_once('"')?;
    let rest = rest.strip_prefix(THINKING_SWITCH_MIDDLE)?;
    let (refused, rest) = rest.split_once('"')?;
    rest.strip_prefix(THINKING_SWITCH_CLOSE)?;
    Some(Attribution {
        path: thinking_type(refused)?.path,
        tier: SignalTier::SelfIdentifying,
        kind: RejectionKind::UnsupportedField,
        presupposes_presence: true,
        replacements: vec![thinking_type(accepted)?.path],
        limit: None,
        echoed: None,
        extra_member: false,
    })
}

/// ``...Invalid 'type': unknown variant `<B>`, expected `<A>` or `<C>` ...``
/// refuses type B and names the listed types. The refused type and every
/// listed one must be in [`THINKING_TYPES`], and the list must not hold the
/// refused type; otherwise it names nothing.
fn unknown_thinking_variant(message: &str) -> Option<Attribution<'static>> {
    let rest = message.strip_prefix(THINKING_VARIANT_LEAD_IN)?;
    let (refused, rest) = rest.split_once('`')?;
    let listed = list_members(
        rest.strip_prefix(THINKING_VARIANT_MIDDLE)?,
        ListMembers::Quoted,
    );
    if listed.is_empty() || listed.contains(&refused) {
        return None;
    }
    let replacements = listed
        .iter()
        .map(|token| thinking_type(token).map(|known| known.path))
        .collect::<Option<Vec<_>>>()?;
    Some(Attribution {
        path: thinking_type(refused)?.path,
        tier: SignalTier::SelfIdentifying,
        kind: RejectionKind::UnsupportedField,
        presupposes_presence: true,
        replacements,
        limit: None,
        echoed: None,
        extra_member: false,
    })
}

fn thinking_type(token: &str) -> Option<&'static ThinkingType> {
    THINKING_TYPES.iter().find(|known| known.token == token)
}

/// `<dotted.path>: <reason>`, the request-validation location prefix.
fn location_prefix(message: &str) -> Option<Attribution<'_>> {
    let (path, reason) = message.split_once(": ")?;
    let listed = reason.strip_prefix(GROUNDED_VALUE_LIST_PREFIX);
    let grounded = listed.is_some() || reason == LOCATION_UNSUPPORTED_FIELD_REASON;
    let tier = if grounded {
        SignalTier::SelfIdentifying
    } else {
        SignalTier::Inferred
    };
    let kind = if reason == LOCATION_UNSUPPORTED_FIELD_REASON {
        RejectionKind::UnsupportedField
    } else {
        RejectionKind::InvalidValue
    };
    Some(Attribution {
        path,
        tier,
        kind,
        presupposes_presence: grounded,
        replacements: listed.map(quoted_list).unwrap_or_default(),
        limit: None,
        echoed: None,
        extra_member: reason == LOCATION_UNSUPPORTED_FIELD_REASON,
    })
}

/// `thinking.enabled.budget_tokens: Input should be greater than or equal to
/// N`, the whole message with N a plain number, on the lanes reports show it
/// on. It does not repeat the budget sent; whether that is below N is the
/// repair's check.
fn thinking_budget_minimum(
    egress: Option<EgressKind>,
    message: &str,
) -> Option<Attribution<'static>> {
    let is_read_on = matches!(
        egress,
        Some(EgressKind::AnthropicApi | EgressKind::BedrockInvoke | EgressKind::BedrockConverse)
    );
    let minimum = message
        .strip_prefix(THINKING_BUDGET_PATH)?
        .strip_prefix(THINKING_BUDGET_MINIMUM_REASON)
        .and_then(canonical_ceiling)?;
    is_read_on.then(|| Attribution {
        path: THINKING_BUDGET_PATH,
        tier: SignalTier::SelfIdentifying,
        kind: RejectionKind::InvalidValue,
        presupposes_presence: true,
        replacements: Vec::new(),
        limit: Some(RejectionValue::Minimum(minimum)),
        echoed: None,
        extra_member: false,
    })
}

/// One of [`PARALLEL_TOOL_CALLS_REFUSALS`], verbatim, at `error.message` or,
/// in a body with no error object, at the top-level `message`. Read on the
/// direct Chat egress alone, and not when `error.param` names another field.
fn refused_parallel_tool_calls(
    egress: Option<EgressKind>,
    parsed: &ParsedErrorBody,
) -> Option<Attribution<'static>> {
    let message = if parsed.is_error_envelope() {
        parsed.error_message()
    } else {
        parsed.value().get("message").and_then(|m| m.as_str())
    }?;
    let names_another = parsed
        .error_param()
        .is_some_and(|param| param != PARALLEL_TOOL_CALLS_KEY);
    let refused = egress == Some(EgressKind::OpenaiCompat)
        && PARALLEL_TOOL_CALLS_REFUSALS.contains(&message)
        && !names_another;
    refused.then(|| Attribution {
        path: PARALLEL_TOOL_CALLS_KEY,
        tier: SignalTier::SelfIdentifying,
        kind: RejectionKind::UnsupportedField,
        presupposes_presence: true,
        replacements: Vec::new(),
        limit: None,
        echoed: None,
        extra_member: false,
    })
}

/// `error.param` alone names a field without saying the field was refused;
/// only the `unsupported_parameter` code or an exact template
/// ([`unsupported_parameter`]) naming the same parameter does. A bare
/// `error.param` may also name a parameter the request is missing, so only a
/// refusal presupposes it was sent.
fn localize_openai(parsed: &ParsedErrorBody) -> Option<Attribution<'_>> {
    let message = parsed.error_message();
    let templated = message.and_then(unsupported_parameter);
    let (path, unsupported) = match parsed.error_param() {
        Some(param) => (
            param,
            parsed.error_code().as_deref() == Some(OPENAI_UNSUPPORTED_CODE)
                || templated == Some(param),
        ),
        None => (templated?, true),
    };
    let kind = if unsupported {
        RejectionKind::UnsupportedField
    } else {
        RejectionKind::InvalidValue
    };
    Some(Attribution {
        path,
        tier: SignalTier::SelfIdentifying,
        kind,
        presupposes_presence: unsupported,
        replacements: Vec::new(),
        limit: None,
        echoed: None,
        extra_member: unsupported,
    })
}

/// `Unsupported parameter: '<x>' is not supported with this model.`,
/// `Unknown parameter: '<x>'.`, or the older `Unrecognized request argument
/// supplied: <x>`.
fn unsupported_parameter(message: &str) -> Option<&str> {
    message
        .strip_prefix(OPENAI_UNSUPPORTED_PREFIX)
        .and_then(|rest| rest.strip_suffix(OPENAI_UNSUPPORTED_SUFFIX))
        .or_else(|| {
            message
                .strip_prefix(OPENAI_UNKNOWN_PREFIX)?
                .strip_suffix(OPENAI_UNKNOWN_SUFFIX)
        })
        .or_else(|| message.strip_prefix(OPENAI_UNRECOGNIZED_PREFIX))
}

/// The row whose path is exactly `segments`. A ranked row's last segment is
/// a level the envelope does not get to choose, so no ranked row resolves
/// here, however the envelope spells its path.
fn resolve(table: FieldRepairTable, segments: &[&str]) -> Option<&'static FieldRepairRow> {
    table.lane_rows().find(|row| {
        !matches!(row.transform, FieldTransform::RankedRewrite { .. })
            && row.path.split('.').eq(segments.iter().copied())
    })
}

/// The [`RAISED_FIELDS`] row `localized` names a minimum for. Any other
/// refusal at its path names no row.
fn raised_row(localized: &LocalizedPath<'_>) -> Option<&'static FieldRepairRow> {
    let Some(RejectionValue::Minimum(_)) = localized.limit else {
        return None;
    };
    RAISED_FIELDS
        .iter()
        .find(|row| row.path.split('.').eq(localized.segments.iter().copied()))
}

/// The canonical segments of `raw`: indices (`.0` or `[0]`) dropped, on
/// Bedrock a leading Converse field bag removed, and on Responses the effort
/// field's `reasoning.effort` spelling read as the Messages one, so every
/// dialect names the effort field one way. `None` when `raw` is not a bounded
/// ASCII dotted path.
fn canonical_segments(dialect: Dialect, raw: &str) -> Option<Vec<&str>> {
    if !is_safe_token(raw) {
        return None;
    }
    let mut segments = Vec::new();
    for segment in raw.split('.') {
        let name = strip_bracket_indices(segment)?;
        if is_index(name) {
            continue;
        }
        if name.is_empty() || !name.bytes().all(is_name_byte) {
            return None;
        }
        segments.push(name);
    }
    if dialect == Dialect::Bedrock && segments.first() == Some(&CONVERSE_FIELD_BAG) {
        segments.remove(0);
    }
    if dialect == Dialect::OpenAiResponses {
        segments = responses_effort_field(segments);
    }
    (!segments.is_empty()).then_some(segments)
}

/// True when the last segment of `raw` is an index (`tools.0`, `tools[0]`).
/// Only meaningful once [`canonical_segments`] accepted `raw`, which proves
/// every bracket holds an index.
fn ends_in_index(raw: &str) -> bool {
    raw.rsplit('.')
        .next()
        .is_some_and(|last| is_index(last) || last.ends_with(']'))
}

fn strip_bracket_indices(segment: &str) -> Option<&str> {
    let mut name = segment;
    while let Some(open) = name.strip_suffix(']') {
        let (head, index) = open.rsplit_once('[')?;
        if !is_index(index) {
            return None;
        }
        name = head;
    }
    Some(name)
}

fn is_name(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(is_name_byte)
}

fn is_index(segment: &str) -> bool {
    !segment.is_empty() && segment.bytes().all(|b| b.is_ascii_digit())
}

const fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

#[cfg(test)]
#[path = "rejection_parser_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "rejection_parser_beta_tests.rs"]
mod beta_tests;

#[cfg(test)]
#[path = "rejection_parser_identity_tests.rs"]
mod identity_tests;

#[cfg(test)]
#[path = "rejection_parser_member_tests.rs"]
mod member_tests;
