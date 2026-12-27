//! Sanitized RFC 6901 pointer naming a location in a wire body.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};

/// Most segments a [`WirePath`] carries; deeper segments are dropped.
pub const MAX_WIRE_PATH_DEPTH: usize = 8;

/// Most bytes a rendered [`WirePath`] occupies. A segment that would push
/// the pointer past this bound coarsens it: that segment and every later one
/// are dropped, so a coarsened pointer names an ancestor of the location and
/// never skips a middle segment.
pub const MAX_WIRE_PATH_LEN: usize = 256;

/// Most bytes an object key may have and still render verbatim.
const MAX_WIRE_KEY_LEN: usize = 32;

/// Segment that stands in for a masked object key. In an edit pattern the
/// same segment matches exactly one array index or one masked key, never a
/// verbatim object key.
pub const WILDCARD_SEGMENT: &str = "*";

/// True when `key` may render verbatim by shape alone: an ASCII identifier
/// (`[A-Za-z_][A-Za-z0-9_-]*`) of at most [`MAX_WIRE_KEY_LEN`] bytes. Such a
/// key never needs RFC 6901 escaping.
pub(super) fn is_identifier_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    key.len() <= MAX_WIRE_KEY_LEN
        && bytes
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Keys whose value reads differently by where they stand; see
/// [`container_scope`].
const PLACED_KEYS: [&str; 2] = ["input", "parameters"];

/// The JSON Schema keywords that render verbatim inside a schema. A fixed
/// public vocabulary, so a keyword names no client data; every other key at
/// a keyword position is masked.
const SCHEMA_KEYWORDS: [&str; 49] = [
    "additionalProperties",
    "properties",
    "items",
    "type",
    "required",
    "enum",
    "const",
    "anyOf",
    "oneOf",
    "allOf",
    "not",
    "$ref",
    "$defs",
    "definitions",
    "description",
    "title",
    "default",
    "format",
    "pattern",
    "minimum",
    "maximum",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "patternProperties",
    "dependentSchemas",
    "prefixItems",
    "contains",
    "if",
    "then",
    "else",
    "nullable",
    "examples",
    "deprecated",
    "readOnly",
    "writeOnly",
    "uniqueItems",
    "multipleOf",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "minProperties",
    "maxProperties",
    "propertyNames",
    "unevaluatedProperties",
    "unevaluatedItems",
    "contentEncoding",
    "contentMediaType",
    "strict",
];

/// Keywords whose value maps client-chosen names to schemas.
const SCHEMA_NAME_MAP_KEYWORDS: [&str; 5] = [
    "properties",
    "$defs",
    "definitions",
    "patternProperties",
    "dependentSchemas",
];

/// Keywords whose value is a schema or an array of schemas.
const SUBSCHEMA_KEYWORDS: [&str; 14] = [
    "additionalProperties",
    "items",
    "prefixItems",
    "anyOf",
    "oneOf",
    "allOf",
    "not",
    "if",
    "then",
    "else",
    "contains",
    "propertyNames",
    "unevaluatedProperties",
    "unevaluatedItems",
];

/// How the object keys directly under a location render.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum KeyScope {
    /// Identifier-shaped keys render verbatim. Any other key is masked and
    /// everything below it stays masked.
    #[default]
    Open,
    /// The value of a member that is a list of blocks or items in the
    /// format: its elements are open. An object there is keyed by whoever
    /// made it, so its keys are masked, at any depth.
    List,
    /// Inside a client-keyed object: every key is masked, at any depth.
    Masked,
    /// A schema object: keywords render verbatim, any other key is masked
    /// and everything below it stays masked.
    Schema,
    /// The value of a name-map keyword: every key is a client-chosen name,
    /// masked, and its value is a schema.
    SchemaNames,
}

impl KeyScope {
    /// Every scope, for callers that track a set of them.
    pub(super) const ALL: [Self; 5] = [
        Self::Open,
        Self::List,
        Self::Masked,
        Self::Schema,
        Self::SchemaNames,
    ];

    /// How object key `key`, under a location in this scope whose rendered
    /// segments are `ancestors`, renders: whether it is verbatim, and the
    /// scope of the location it opens.
    pub(super) fn key(self, ancestors: &[&str], key: &str) -> (bool, Self) {
        match self {
            Self::Open if is_identifier_key(key) => (true, container_scope(ancestors, key)),
            Self::Open => (false, Self::Masked),
            Self::List | Self::Masked => (false, Self::Masked),
            Self::Schema if SCHEMA_KEYWORDS.contains(&key) => (true, keyword_scope(key)),
            Self::Schema => (false, Self::Masked),
            Self::SchemaNames => (false, Self::Schema),
        }
    }

    /// The scope below a masked key in this scope.
    pub(super) fn masked_key(self) -> Self {
        self.key(&[], "").1
    }

    /// The scope of an array element in this scope.
    pub(super) const fn element(self) -> Self {
        match self {
            Self::List => Self::Open,
            other => other,
        }
    }
}

/// The scope a schema keyword's value takes.
fn keyword_scope(keyword: &str) -> KeyScope {
    if SCHEMA_NAME_MAP_KEYWORDS.contains(&keyword) {
        KeyScope::SchemaNames
    } else if SUBSCHEMA_KEYWORDS.contains(&keyword) {
        KeyScope::Schema
    } else {
        KeyScope::Masked
    }
}

/// The scope verbatim key `key`, placed under the open location whose
/// rendered segments are `ancestors`, opens.
///
/// Masked are the maps whose keys the client, its user or a tool names:
/// metadata, tags and labels, the arguments and examples of a tool, header maps, prompt
/// variables, token biases, template arguments, a shell's environment, a
/// file's attributes and a toolset's tools. Lists are the members that hold
/// blocks or items, or else a value of a tool's own making. Schemas are those
/// of a tool and of a structured answer.
fn container_scope(ancestors: &[&str], key: &str) -> KeyScope {
    match key {
        "metadata"
        | "client_metadata"
        | "arguments"
        | "input_examples"
        | "headers"
        | "extra_headers"
        | "variables"
        | "logit_bias"
        | "chat_template_kwargs"
        | "provider_extras"
        | "env"
        | "attributes"
        | "tags"
        | "labels"
        | "configs" => KeyScope::Masked,
        "input" if !ancestors.is_empty() => KeyScope::Masked,
        "input" | "output" | "content" | "annotations" => KeyScope::List,
        "input_schema" | "inputSchema" | "output_schema" | "outputSchema" | "schema" => {
            KeyScope::Schema
        }
        "parameters"
            if ancestors
                .iter()
                .any(|key| ["tools", "functions"].contains(key)) =>
        {
            KeyScope::Schema
        }
        _ => KeyScope::Open,
    }
}

/// RFC 6901 JSON pointer over a wire body, safe to log or use as a label.
///
/// An object key renders verbatim only when it is an ASCII identifier
/// (`[A-Za-z_][A-Za-z0-9_-]*`, at most 32 bytes) AND no ancestor opens an
/// object whose keys the client, its user or a tool chooses (`metadata`, a
/// tool call's arguments, a tool's output, a header map, among others).
/// Inside a schema (a tool's, a structured answer's) only JSON Schema keywords
/// render verbatim; property names and every other key are masked. A masked
/// key is replaced by [`WILDCARD_SEGMENT`], so neither arbitrary text nor a
/// client-chosen name can reach a log line or a status row. The
/// pointer is bounded to [`MAX_WIRE_PATH_DEPTH`] segments and
/// [`MAX_WIRE_PATH_LEN`] bytes; a
/// pointer that dropped a segment to stay inside either bound is coarsened.
/// The root pointer is the empty string.
///
/// Besides the rendered text, a pointer remembers which of its segments an
/// edit-pattern wildcard may match: array indices and masked keys.
///
/// Equality, ordering and hashing compare the rendered pointer only.
#[derive(Debug, Clone, Default)]
pub struct WirePath {
    pointer: String,
    coarsened: bool,
    /// Bit `i` is set when segment `i` is an array index or a masked key.
    wildcard_mask: u8,
    /// How the object keys directly under this location render.
    scope: KeyScope,
}

impl WirePath {
    /// The root pointer (`""`).
    pub const fn root() -> Self {
        Self {
            pointer: String::new(),
            coarsened: false,
            wildcard_mask: 0,
            scope: KeyScope::Open,
        }
    }

    /// Build a pointer from raw (unescaped) object keys, in order.
    pub fn from_segments<'s, I>(segments: I) -> Self
    where
        I: IntoIterator<Item = &'s str>,
    {
        segments
            .into_iter()
            .fold(Self::root(), |path, segment| path.child(segment))
    }

    /// This pointer extended by one raw (unescaped) object key, masked
    /// unless it may render verbatim. Returns a coarsened copy, without the
    /// key, once either bound would be exceeded.
    pub fn child(&self, segment: &str) -> Self {
        let (verbatim, scope) = if self.scope == KeyScope::Open && PLACED_KEYS.contains(&segment) {
            self.scope
                .key(&self.segments().collect::<Vec<_>>(), segment)
        } else {
            self.scope.key(&[], segment)
        };
        if verbatim {
            self.push(segment, false, scope)
        } else {
            self.push(WILDCARD_SEGMENT, true, scope)
        }
    }

    /// This pointer extended by one array index. Returns a coarsened copy,
    /// without the index, once either bound would be exceeded.
    pub fn index(&self, index: usize) -> Self {
        self.push(&index.to_string(), true, self.scope.element())
    }

    /// True when a segment was dropped to keep the pointer inside its
    /// bounds, so it names an ancestor of the location rather than the
    /// location itself.
    pub const fn is_coarsened(&self) -> bool {
        self.coarsened
    }

    /// True when segment `position` is an array index or a masked key.
    pub(super) fn is_wildcard_segment(&self, position: usize) -> bool {
        u32::try_from(position)
            .ok()
            .and_then(|shift| 1u8.checked_shl(shift))
            .is_some_and(|bit| self.wildcard_mask & bit != 0)
    }

    fn push(&self, rendered: &str, wildcard: bool, scope: KeyScope) -> Self {
        let depth = self.depth();
        if self.coarsened
            || depth >= MAX_WIRE_PATH_DEPTH
            || self.pointer.len() + 1 + rendered.len() > MAX_WIRE_PATH_LEN
        {
            return Self {
                coarsened: true,
                ..self.clone()
            };
        }
        let bit = u32::try_from(depth)
            .ok()
            .and_then(|shift| 1u8.checked_shl(shift))
            .filter(|_| wildcard)
            .unwrap_or(0);
        let mut pointer = String::with_capacity(self.pointer.len() + 1 + rendered.len());
        pointer.push_str(&self.pointer);
        pointer.push('/');
        pointer.push_str(rendered);
        Self {
            pointer,
            coarsened: false,
            wildcard_mask: self.wildcard_mask | bit,
            scope,
        }
    }

    /// Number of segments.
    pub fn depth(&self) -> usize {
        self.pointer.bytes().filter(|b| *b == b'/').count()
    }

    /// The rendered segments, in order. No rendered segment needs RFC 6901
    /// escaping.
    pub fn segments(&self) -> impl Iterator<Item = &str> {
        self.pointer.split('/').skip(1)
    }

    /// The rendered pointer.
    pub fn as_str(&self) -> &str {
        &self.pointer
    }

    /// The pointer as an edit pattern: every array index and masked key
    /// renders as [`WILDCARD_SEGMENT`], so pointers that differ only in
    /// their indices share one pattern.
    pub fn pattern(&self) -> String {
        let mut pattern = String::with_capacity(self.pointer.len());
        for (position, segment) in self.segments().enumerate() {
            pattern.push('/');
            pattern.push_str(if self.is_wildcard_segment(position) {
                WILDCARD_SEGMENT
            } else {
                segment
            });
        }
        pattern
    }
}

impl PartialEq for WirePath {
    fn eq(&self, other: &Self) -> bool {
        self.pointer == other.pointer
    }
}

impl Eq for WirePath {}

impl Hash for WirePath {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.pointer.hash(state);
    }
}

impl PartialOrd for WirePath {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for WirePath {
    fn cmp(&self, other: &Self) -> Ordering {
        self.pointer.cmp(&other.pointer)
    }
}

impl fmt::Display for WirePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.pointer)
    }
}

#[cfg(test)]
#[path = "path_tests.rs"]
mod tests;
