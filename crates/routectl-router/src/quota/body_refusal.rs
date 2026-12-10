//! What a usage body may say about itself in a log line.
//!
//! A refusal names the [`BodyError`] variant, the member path the reducer was
//! reading, and the body's top-level member names with their JSON types. A
//! member the reducer skipped names itself and its own member names with
//! their JSON types. Never a value: no number, no string content, no token.
//!
//! Every name these types hold went through [`sanitize_member_name`]: their
//! fields are private, so the sanitizing constructors are the only way in.
//!
//! # The name rule
//!
//! Member names are vendor text, and the list syntax (`name:type` joined by
//! `,`, a path joined by `.`) is this module's own. So a name is written as it
//! is only in `[A-Za-z0-9_-]`; every other character becomes `?`, which keeps
//! a name from spelling a separator, a second field or a control sequence
//! whatever sink renders it. A name longer than [`MAX_LOGGED_NAME_CHARS`] is
//! cut and marked with `~`, and at most [`MAX_LOGGED_MEMBERS`] names are
//! listed, with the rest counted.

use serde_json::{Map, Value};

use super::reduce::RejectionReason;
use super::usage_body::BodyError;

/// The longest member name written to a log line, in characters.
pub const MAX_LOGGED_NAME_CHARS: usize = 64;

/// The most member names one list carries.
pub const MAX_LOGGED_MEMBERS: usize = 32;

const NAME_REPLACEMENT: char = '?';
const NAME_CUT_MARK: char = '~';

/// A reducer refusal plus the member path it was reading, already sanitized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    error: BodyError,
    member: Option<String>,
}

impl Refusal {
    pub const fn error(&self) -> BodyError {
        self.error
    }

    /// A member the shape requires was absent from its object.
    pub fn missing(name: &str) -> Self {
        Self::from(BodyError::MissingMember).within(name)
    }

    /// The same refusal as seen from the member `name` that contains it.
    fn within(self, name: &str) -> Self {
        let name = sanitize_member_name(name);
        let member = match self.member {
            Some(inner) => format!("{name}.{inner}"),
            None => name,
        };
        Self {
            error: self.error,
            member: Some(member),
        }
    }
}

impl From<BodyError> for Refusal {
    fn from(error: BodyError) -> Self {
        Self {
            error,
            member: None,
        }
    }
}

impl From<RejectionReason> for Refusal {
    fn from(reason: RejectionReason) -> Self {
        BodyError::Window(reason).into()
    }
}

/// Attach the member a failed read was inside.
pub trait InMember<T> {
    fn in_member(self, name: &str) -> Result<T, Refusal>;
}

impl<T, E: Into<Refusal>> InMember<T> for Result<T, E> {
    fn in_member(self, name: &str) -> Result<T, Refusal> {
        self.map_err(|error| error.into().within(name))
    }
}

/// A refused body, described for the log line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyRefusal {
    error: BodyError,
    member: Option<String>,
    members: Option<MemberList>,
}

impl BodyRefusal {
    /// Describe `refusal` of a body whose top-level members are `members`.
    pub fn new(refusal: Refusal, members: Option<&Map<String, Value>>) -> Self {
        Self {
            error: refusal.error,
            member: refusal.member,
            members: members.map(MemberList::of),
        }
    }

    pub const fn error(&self) -> BodyError {
        self.error
    }

    /// The sanitized member path the reducer was reading, when the refusal
    /// is about one member.
    pub fn member(&self) -> Option<&str> {
        self.member.as_deref()
    }

    /// The body's top-level members, when it parsed to an object.
    pub const fn members(&self) -> Option<&MemberList> {
        self.members.as_ref()
    }

    /// The variant as one fixed snake_case word. A refusal by the window
    /// model is `window`; its reason is the line's own `reason` field.
    pub const fn error_word(&self) -> &'static str {
        match self.error {
            BodyError::Empty => "empty",
            BodyError::TooLarge => "too_large",
            BodyError::NotJson => "not_json",
            BodyError::DuplicateKey => "duplicate_key",
            BodyError::MissingMember => "missing_member",
            BodyError::WrongType => "wrong_type",
            BodyError::InvalidTimestamp => "invalid_timestamp",
            BodyError::InvalidPercent => "invalid_percent",
            BodyError::NonCanonicalScope => "non_canonical_scope",
            BodyError::TooManyWindows => "too_many_windows",
            BodyError::DuplicateWindow => "duplicate_window",
            BodyError::Window(_) => "window",
        }
    }
}

/// A member the reducer skipped as not being a window, described for the
/// log line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedMember {
    vendor: &'static str,
    member: String,
    members: MemberList,
}

impl SkippedMember {
    /// Describe `vendor`'s skipped member `name`, an object whose own members
    /// are `object`.
    pub fn of(vendor: &'static str, name: &str, object: &Map<String, Value>) -> Self {
        Self {
            vendor,
            member: sanitize_member_name(name),
            members: MemberList::of(object),
        }
    }

    pub const fn vendor(&self) -> &'static str {
        self.vendor
    }

    /// The skipped member's sanitized name.
    pub fn member(&self) -> &str {
        &self.member
    }

    /// The skipped object's own member names and types.
    pub const fn members(&self) -> &MemberList {
        &self.members
    }
}

/// Member names with their JSON types, bounded by count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberList {
    listed: String,
    omitted: usize,
}

impl MemberList {
    /// `name:type` pairs joined by `,`, in the map's iteration order.
    pub fn listed(&self) -> &str {
        &self.listed
    }

    /// How many names the count cap left out.
    pub const fn omitted(&self) -> usize {
        self.omitted
    }

    fn of(members: &Map<String, Value>) -> Self {
        let listed = members
            .iter()
            .take(MAX_LOGGED_MEMBERS)
            .map(|(name, value)| format!("{}:{}", sanitize_member_name(name), json_type(value)))
            .collect::<Vec<_>>()
            .join(",");
        Self {
            listed,
            omitted: members.len().saturating_sub(MAX_LOGGED_MEMBERS),
        }
    }
}

const fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// A member name in the one layout a log line may carry (see the module doc).
pub fn sanitize_member_name(name: &str) -> String {
    let mut out: String = name
        .chars()
        .take(MAX_LOGGED_NAME_CHARS)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                NAME_REPLACEMENT
            }
        })
        .collect();
    if name.chars().nth(MAX_LOGGED_NAME_CHARS).is_some() {
        out.push(NAME_CUT_MARK);
    }
    out
}

#[cfg(test)]
#[path = "body_refusal_tests.rs"]
mod body_refusal_tests;
