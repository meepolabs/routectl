//! Why a provider's reply could not be read, in words that hold no value of
//! the reply: the path of the member at fault, and that it is missing or which
//! type it has against the one expected.
//!
//! The text of a `serde_json` error quotes values, so it is never the source
//! of a [`ReplyDefect`]. A reply that failed its typed read is read again,
//! from its parsed JSON, by a deserializer whose error type IS the defect:
//! serde hands that type the mismatch as data, and only the kinds are kept.

use std::cell::Cell;
use std::fmt;
use std::marker::PhantomData;
use std::ops::Deref;

use serde::de::value::MapAccessDeserializer;
use serde::de::{
    self, DeserializeOwned, DeserializeSeed, Deserializer, Expected, IntoDeserializer, MapAccess,
    SeqAccess, Unexpected, Visitor,
};
use serde_json::{Map, Value};

use crate::{sanitize_for_log_with_cap, scrub_upstream_text};

/// Longest a member name is rendered. The upstream may have chosen it.
const MAX_NAME_CHARS: usize = 64;
/// A path this long takes no further outer segments and opens with `...`.
const MAX_PATH_CHARS: usize = 160;
const PATH_CUT: &str = "...";
/// Most values tried when a path has to be found again; each is one more read
/// of the whole reply.
const MAX_CANDIDATES: usize = 16;

/// What is wrong with a reply routectl could not read. Holds no value of the
/// reply; its Display is safe for any log line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyDefect {
    path: String,
    what: What,
    /// The path ends at a value the fault is inside of.
    is_inside: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum What {
    Missing,
    Mismatch {
        expected: &'static str,
        found: &'static str,
        /// The type fits and the value does not.
        by_value: bool,
    },
    /// Refused for a reason only a free text gives, which is not kept.
    Shape {
        found: Option<&'static str>,
    },
    Json {
        is_cut: bool,
        line: usize,
        column: usize,
    },
    Fixed(&'static str),
    /// The rendered `what` of a defect a nested read found.
    Nested(String),
}

impl fmt::Display for What {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("missing"),
            Self::Mismatch {
                expected,
                found,
                by_value,
            } => {
                write!(f, "expected {expected}, found {found}")?;
                match (*by_value, *found) {
                    (false, _) => Ok(()),
                    (true, "integer" | "negative integer" | "decimal") => {
                        f.write_str(" out of range")
                    }
                    (true, _) => f.write_str(" not accepted"),
                }
            }
            Self::Shape { found: Some(found) } => write!(f, "unexpected shape, found {found}"),
            Self::Shape { found: None } => f.write_str("unexpected shape"),
            Self::Json {
                is_cut,
                line,
                column,
            } => {
                let what = if *is_cut { "incomplete" } else { "invalid" };
                write!(f, "{what} JSON at line {line} column {column}")
            }
            Self::Fixed(what) => f.write_str(what),
            Self::Nested(what) => f.write_str(what),
        }
    }
}

impl fmt::Display for ReplyDefect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            write!(f, "{}", self.what)
        } else {
            write!(f, "{}: {}", self.path, self.what)
        }
    }
}

impl std::error::Error for ReplyDefect {}

impl ReplyDefect {
    const fn new(what: What) -> Self {
        Self {
            path: String::new(),
            what,
            is_inside: false,
        }
    }

    /// A defect of the whole reply or chunk.
    pub const fn whole(what: &'static str) -> Self {
        Self::new(What::Fixed(what))
    }

    /// A defect of the member at `path`.
    pub fn at(path: &'static str, what: &'static str) -> Self {
        Self::whole(what).within(path)
    }

    /// The defect of `found` where the `expected` JSON type belongs.
    pub fn mismatch(expected: &'static str, found: &Value) -> Self {
        Self::new(What::Mismatch {
            expected,
            found: kind_of(found),
            by_value: false,
        })
    }

    /// The defect of an object whose member `name` is not the `expected`
    /// JSON type: `found` is what the object holds there, if anything.
    pub fn member(name: &'static str, expected: &'static str, found: Option<&Value>) -> Self {
        found
            .map_or_else(
                || Self::new(What::Missing),
                |found| Self::mismatch(expected, found),
            )
            .within(name)
    }

    /// Why `raw` does not read as a `T`.
    pub fn in_value<T: DeserializeOwned>(raw: &Value) -> Self {
        // A second read that succeeds disagrees with the first; nothing is
        // known then but that the first refused it.
        match read::<T>(raw).err() {
            None => Self::new(What::Shape { found: None }),
            Some(defect) if defect.is_inside => defect.located::<T>(raw),
            Some(defect) => defect,
        }
    }

    /// Why the JSON text `raw` did not read as a `T`, given the `error` of
    /// that read. Only the kind and position of `error` are used.
    pub fn in_json<T: DeserializeOwned>(raw: &[u8], error: &serde_json::Error) -> Self {
        if error.is_data()
            && let Ok(value) = serde_json::from_slice::<Value>(raw)
        {
            return Self::in_value::<T>(&value);
        }
        Self::new(What::Json {
            is_cut: error.is_eof(),
            line: error.line(),
            column: error.column(),
        })
    }

    /// This defect as seen from an object holding the faulty value under
    /// `name`.
    #[must_use]
    pub fn within(self, name: &str) -> Self {
        let name = sanitize_for_log_with_cap(&scrub_upstream_text(name), MAX_NAME_CHARS);
        self.prefixed(name)
    }

    fn prefixed(mut self, segment: String) -> Self {
        if self.path.starts_with(PATH_CUT) {
            return self;
        }
        let joint = if self.path.is_empty() || self.path.starts_with('[') {
            ""
        } else {
            "."
        };
        self.path = if self.path.len() + segment.len() > MAX_PATH_CHARS {
            format!("{PATH_CUT}{}", self.path)
        } else {
            format!("{segment}{joint}{}", self.path)
        };
        self
    }

    /// Settle a defect raised while `value` was read. `is_buffered` when the
    /// reader took members out of `value` and judged them itself, as a tagged
    /// enum does: the mismatch is then of something inside `value`, whose path
    /// serde lost.
    fn settled(mut self, value: &Value, is_buffered: bool) -> Self {
        if self.path.is_empty() {
            match &mut self.what {
                What::Shape { found } => *found = Some(kind_of(value)),
                What::Mismatch { .. } => self.is_inside = is_buffered,
                _ => {}
            }
        }
        self
    }

    /// The path a tagged enum lost. The faulty value is the one that, given
    /// the expected type instead, is no longer what the read stops at.
    fn located<T: DeserializeOwned>(mut self, raw: &Value) -> Self {
        let What::Mismatch {
            expected, found, ..
        } = self.what
        else {
            return self;
        };
        let mut ways = Vec::new();
        let is_sought = |way: &[Step]| path_of(way).starts_with(&self.path);
        ways_to_kind(raw, found, &is_sought, &mut Vec::new(), &mut ways);
        let mut trial = raw.clone();
        let culprit = ways.into_iter().find(|way| {
            let Some(stand_in) = stand_in(expected) else {
                return false;
            };
            let refused_as = kind_of(&stand_in);
            let Some(place) = value_at(&mut trial, way) else {
                return false;
            };
            let original = std::mem::replace(place, stand_in);
            let outcome = read::<T>(&trial);
            if let Some(place) = value_at(&mut trial, way) {
                *place = original;
            }
            outcome.err().is_none_or(|next| {
                let refuses_stand_in =
                    matches!(next.what, What::Mismatch { found, .. } if found == refused_as);
                next != self && !refuses_stand_in
            })
        });
        self.is_inside = false;
        match culprit {
            Some(way) => {
                self.path = path_of(&way);
                self
            }
            None if self.path.is_empty() => self.prefixed("*".to_string()),
            None => {
                self.path.push_str(".*");
                self
            }
        }
    }
}

/// One step from a JSON value to a value inside it.
#[derive(Clone)]
enum Step {
    Member(String),
    Entry(usize),
}

/// The ways to everything inside `value` of the JSON type `kind`, at most
/// [`MAX_CANDIDATES`] that `is_sought` accepts.
fn ways_to_kind(
    value: &Value,
    kind: &str,
    is_sought: &dyn Fn(&[Step]) -> bool,
    way: &mut Vec<Step>,
    found: &mut Vec<Vec<Step>>,
) {
    let mut visit = |step: Step, inner: &Value| {
        if found.len() >= MAX_CANDIDATES {
            return;
        }
        way.push(step);
        if kind_of(inner) == kind && is_sought(way) {
            found.push(way.clone());
        }
        ways_to_kind(inner, kind, is_sought, way, found);
        way.pop();
    };
    match value {
        Value::Object(members) => {
            for (name, inner) in members {
                visit(Step::Member(name.clone()), inner);
            }
        }
        Value::Array(items) => {
            for (index, inner) in items.iter().enumerate() {
                visit(Step::Entry(index), inner);
            }
        }
        _ => {}
    }
}

fn path_of(way: &[Step]) -> String {
    way.iter()
        .rev()
        .fold(ReplyDefect::whole(""), |defect, step| match step {
            Step::Member(name) => defect.within(name),
            Step::Entry(index) => defect.prefixed(format!("[{index}]")),
        })
        .path
}

fn value_at<'v>(value: &'v mut Value, way: &[Step]) -> Option<&'v mut Value> {
    way.iter().try_fold(value, |value, step| match step {
        Step::Member(name) => value.get_mut(name.as_str()),
        Step::Entry(index) => value.get_mut(*index),
    })
}

/// A value of the type [`expected_type`] names.
fn stand_in(expected: &str) -> Option<Value> {
    Some(match expected {
        "string" => Value::String(String::new()),
        "object" => Value::Object(Map::new()),
        "array" => Value::Array(Vec::new()),
        "boolean" => Value::Bool(false),
        "another type" => return None,
        _ => Value::from(0),
    })
}

/// The JSON type of `value`, numbers told apart by what an integer type
/// accepts.
fn kind_of(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_u64() => "integer",
        Value::Number(n) if n.is_i64() => "negative integer",
        Value::Number(_) => "decimal",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

const fn kind_of_unexpected(found: &Unexpected<'_>) -> &'static str {
    match found {
        Unexpected::Bool(_) => "boolean",
        Unexpected::Unsigned(_) => "integer",
        Unexpected::Signed(_) => "negative integer",
        Unexpected::Float(_) => "decimal",
        Unexpected::Char(_) | Unexpected::Str(_) | Unexpected::Bytes(_) => "string",
        Unexpected::Unit | Unexpected::Option => "null",
        Unexpected::Seq => "array",
        Unexpected::Map => "object",
        _ => "another type",
    }
}

/// The JSON type a visitor's own words ask for. Words not known here are not
/// passed on: a visitor could format anything into them.
fn expected_type(expected: &dyn Expected) -> &'static str {
    const NUMBERS: [&str; 12] = [
        "i8", "i16", "i32", "i64", "isize", "u8", "u16", "u32", "u64", "usize", "f32", "f64",
    ];
    const OBJECTS: [&str; 4] = ["struct ", "a map", "an object", "a content block object"];
    let words = expected.to_string();
    if let Some(number) = NUMBERS.into_iter().find(|name| *name == words) {
        return number;
    }
    if OBJECTS.into_iter().any(|lead| words.starts_with(lead)) {
        return "object";
    }
    match words.as_str() {
        "a string" | "string" | "variant identifier" | "field identifier" => "string",
        "a boolean" => "boolean",
        "a sequence" => "array",
        _ => "another type",
    }
}

impl de::Error for ReplyDefect {
    /// Keeps the text of a defect a nested read found, and of nothing else:
    /// any other message may quote the reply.
    fn custom<T: fmt::Display>(msg: T) -> Self {
        if std::any::type_name::<T>() != std::any::type_name::<Self>() {
            return Self::new(What::Shape { found: None });
        }
        let text = msg.to_string();
        // No `what` holds the separator, so the last one ends the path.
        let (path, what) = text.rsplit_once(": ").unwrap_or(("", &text));
        Self {
            path: path.to_string(),
            what: What::Nested(what.to_string()),
            is_inside: false,
        }
    }

    fn invalid_type(found: Unexpected<'_>, expected: &dyn Expected) -> Self {
        Self::new(What::Mismatch {
            expected: expected_type(expected),
            found: kind_of_unexpected(&found),
            by_value: false,
        })
    }

    fn invalid_value(found: Unexpected<'_>, expected: &dyn Expected) -> Self {
        Self::new(What::Mismatch {
            expected: expected_type(expected),
            found: kind_of_unexpected(&found),
            by_value: true,
        })
    }

    fn invalid_length(_: usize, _: &dyn Expected) -> Self {
        Self::whole("wrong number of entries")
    }

    fn unknown_variant(_: &str, _: &'static [&'static str]) -> Self {
        Self::whole("not one of the accepted values")
    }

    fn unknown_field(name: &str, _: &'static [&'static str]) -> Self {
        Self::whole("not an accepted member").within(name)
    }

    fn missing_field(name: &'static str) -> Self {
        Self::new(What::Missing).within(name)
    }

    fn duplicate_field(name: &'static str) -> Self {
        Self::whole("given twice").within(name)
    }
}

/// Read `raw` as a `T`, or say why it is not one.
pub fn read_reply<T: DeserializeOwned>(raw: &Value) -> Result<T, ReplyDefect> {
    T::deserialize(raw).map_err(|_| ReplyDefect::in_value::<T>(raw))
}

fn read<T: DeserializeOwned>(raw: &Value) -> Result<T, ReplyDefect> {
    read_seed(PhantomData, raw)
}

/// Read `value` by `seed`. A tagged enum raises its error only after it has
/// taken everything out of its [`Reader`], so the error is settled here.
fn read_seed<'de, S: DeserializeSeed<'de>>(
    seed: S,
    value: &'de Value,
) -> Result<S::Value, ReplyDefect> {
    let is_read = Cell::new(false);
    seed.deserialize(Reader {
        value,
        is_read: &is_read,
    })
    .map_err(|defect| defect.settled(value, is_read.get()))
}

/// Reads parsed JSON as `serde_json` does, with [`ReplyDefect`] as its error
/// and each error placed as it passes the object or array it came out of.
#[derive(Clone, Copy)]
struct Reader<'de, 'r> {
    value: &'de Value,
    /// Set once something is taken out of `value`.
    is_read: &'r Cell<bool>,
}

impl<'de> Deserializer<'de> for Reader<'de, '_> {
    type Error = ReplyDefect;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ReplyDefect> {
        match self.value {
            Value::Null => visitor.visit_unit(),
            Value::Bool(b) => visitor.visit_bool(*b),
            Value::Number(n) => match (n.as_u64(), n.as_i64(), n.as_f64()) {
                (Some(n), _, _) => visitor.visit_u64(n),
                (_, Some(n), _) => visitor.visit_i64(n),
                (_, _, n) => visitor.visit_f64(n.unwrap_or(f64::NAN)),
            },
            Value::String(s) => visitor.visit_borrowed_str(s),
            Value::Array(items) => visitor.visit_seq(Items {
                items: items.iter().enumerate(),
                is_read: self.is_read,
            }),
            Value::Object(members) => visitor.visit_map(Members::new(members, self.is_read)),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ReplyDefect> {
        if self.value.is_null() {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, ReplyDefect> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, ReplyDefect> {
        match self.value {
            Value::String(s) => visitor.visit_enum(s.as_str().into_deserializer()),
            Value::Object(members) => visitor.visit_enum(MapAccessDeserializer::new(Members::new(
                members,
                self.is_read,
            ))),
            other => Err(ReplyDefect::mismatch("string", other)),
        }
    }

    /// A derived struct also reads from an array, so an array that fails names
    /// the object it stands for and not the entry the struct stopped at.
    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _members: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, ReplyDefect> {
        self.deserialize_any(visitor).map_err(|defect| {
            if self.value.is_array() {
                self.is_read.set(false);
                ReplyDefect::mismatch("object", self.value)
            } else {
                defect
            }
        })
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf unit unit_struct seq tuple tuple_struct map
        identifier ignored_any
    }
}

struct Items<'de, 'r> {
    items: std::iter::Enumerate<std::slice::Iter<'de, Value>>,
    is_read: &'r Cell<bool>,
}

impl<'de> SeqAccess<'de> for Items<'de, '_> {
    type Error = ReplyDefect;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, ReplyDefect> {
        self.is_read.set(true);
        let Some((index, item)) = self.items.next() else {
            return Ok(None);
        };
        read_seed(seed, item)
            .map(Some)
            .map_err(|defect| defect.prefixed(format!("[{index}]")))
    }
}

struct Members<'de, 'r> {
    members: serde_json::map::Iter<'de>,
    pending: Option<(&'de str, &'de Value)>,
    is_read: &'r Cell<bool>,
}

impl<'de, 'r> Members<'de, 'r> {
    fn new(members: &'de Map<String, Value>, is_read: &'r Cell<bool>) -> Self {
        Self {
            members: members.iter(),
            pending: None,
            is_read,
        }
    }
}

impl<'de> MapAccess<'de> for Members<'de, '_> {
    type Error = ReplyDefect;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, ReplyDefect> {
        self.is_read.set(true);
        let Some((name, value)) = self.members.next() else {
            return Ok(None);
        };
        self.pending = Some((name, value));
        let key: de::value::BorrowedStrDeserializer<'de, ReplyDefect> =
            de::value::BorrowedStrDeserializer::new(name);
        seed.deserialize(key).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, ReplyDefect> {
        let Some((name, value)) = self.pending.take() else {
            return Err(ReplyDefect::new(What::Shape { found: None }));
        };
        read_seed(seed, value).map_err(|defect| defect.within(name))
    }
}

/// The text of an error about reading a reply, and what is known of its cause.
/// The text may quote the reply and reaches a client, scrubbed; the cause
/// never does and is what the logs show.
#[derive(Clone, PartialEq, Eq)]
pub struct ReplyFault {
    text: String,
    cause: Option<FaultCause>,
}

#[derive(Clone, PartialEq, Eq)]
enum FaultCause {
    Cut,
    Rejected(Box<ReplyDefect>),
}

impl ReplyFault {
    /// The reply's bytes stopped before its end.
    pub fn cut(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            cause: Some(FaultCause::Cut),
        }
    }

    /// The reply holds something routectl cannot accept.
    pub fn rejected(text: impl Into<String>, defect: ReplyDefect) -> Self {
        Self {
            text: text.into(),
            cause: Some(FaultCause::Rejected(Box::new(defect))),
        }
    }

    /// Whether the reply's bytes stopped before its end.
    pub const fn is_cut(&self) -> bool {
        matches!(self.cause, Some(FaultCause::Cut))
    }

    /// What was wrong with the reply, when it was read and refused.
    pub fn defect(&self) -> Option<&ReplyDefect> {
        match &self.cause {
            Some(FaultCause::Rejected(defect)) => Some(defect),
            _ => None,
        }
    }

    /// The text for a log line: the defect, else the scrubbed text.
    fn log_text(&self) -> String {
        self.defect().map_or_else(
            || scrub_upstream_text(&self.text).into_owned(),
            ToString::to_string,
        )
    }
}

/// Renders the text for a log line, never the raw text.
impl fmt::Display for ReplyFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.log_text())
    }
}

/// As the Display, quoted.
impl fmt::Debug for ReplyFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.log_text(), f)
    }
}

impl Deref for ReplyFault {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

impl From<String> for ReplyFault {
    fn from(text: String) -> Self {
        Self { text, cause: None }
    }
}

impl From<&str> for ReplyFault {
    fn from(text: &str) -> Self {
        text.to_string().into()
    }
}

impl From<ReplyDefect> for ReplyFault {
    fn from(defect: ReplyDefect) -> Self {
        Self::rejected(defect.to_string(), defect)
    }
}

/// How a stream failed, as far as its log line tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamFailureKind {
    /// The provider sent something routectl cannot accept.
    RejectedChunk,
    /// The provider's bytes stopped before the reply's end.
    ConnectionCut,
    /// The provider reported an error inside the stream.
    ProviderError,
    /// Anything else, such as a limit of routectl's own.
    Other,
}

impl StreamFailureKind {
    /// The stable log token.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RejectedChunk => "rejected_chunk",
            Self::ConnectionCut => "connection_cut",
            Self::ProviderError => "provider_error",
            Self::Other => "other",
        }
    }
}

#[cfg(test)]
#[path = "reply_defect_tests.rs"]
mod tests;
