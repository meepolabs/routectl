//! Writes a synthetic request from the text of an outline alone and checks
//! that it has the same outline.

use serde_json::{Map, Value, json};

use super::bodies::{body_of, ordinary_session};
use super::outline;
use super::shape::{size_of, size_range};
use crate::wire_check::lane::IngressDialect::{self, Anthropic, Chat, Responses};

/// A client word no list holds.
const UNLISTED: &str = "zz";

/// Reads one description from the front of a text.
struct Reader<'t> {
    rest: &'t str,
}

impl<'t> Reader<'t> {
    fn eat(&mut self, expected: &str) -> bool {
        let rest = self.rest.strip_prefix(expected);
        self.rest = rest.unwrap_or(self.rest);
        rest.is_some()
    }

    fn word(&mut self) -> &'t str {
        let is_end = |c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.');
        let (word, rest) = self
            .rest
            .split_at(self.rest.find(is_end).unwrap_or(self.rest.len()));
        assert!(!word.is_empty(), "no word at {:?}", self.rest);
        self.rest = rest;
        word
    }

    fn count(&mut self) -> usize {
        let word = self.word();
        word.parse()
            .unwrap_or_else(|_| panic!("not a count: {word:?}"))
    }

    /// The items of a list whose bracket is open, repeats written out.
    fn items(&mut self) -> Vec<Value> {
        let mut items = Vec::new();
        while !self.eat("]") {
            let item = self.element(false);
            let times = if self.eat(" x") { self.count() } else { 1 };
            items.extend(std::iter::repeat_n(item, times));
            self.eat(",");
        }
        items
    }

    /// A message, an item or a block. A message names its role alone.
    fn element(&mut self, is_message: bool) -> Value {
        let head = self.word();
        if let Some(plain) = plain_value(head) {
            return plain;
        }
        let mut object = Map::new();
        if self.eat(":") {
            object.insert("role".into(), json!(client_word(self.word())));
        }
        let key = if is_message && object.is_empty() {
            "role"
        } else {
            "type"
        };
        if head != "untyped" {
            object.insert(key.into(), json!(client_word(head)));
        }
        self.body(&mut object);
        Value::Object(object)
    }

    /// The content and the members of an object whose head is read.
    fn body(&mut self, object: &mut Map<String, Value>) {
        if self.eat("(") {
            let content = plain_value(self.word()).expect("a JSON type");
            object.insert("content".into(), content);
            assert!(self.eat(")"), "{:?}", self.rest);
        } else if self.eat("[") {
            object.insert("content".into(), json!(self.items()));
        }
        if self.eat("{") {
            while !self.eat("}") {
                self.member(object);
                self.eat(",");
            }
        }
    }

    fn member(&mut self, object: &mut Map<String, Value>) {
        if self.eat("+") {
            for n in 0..self.count() {
                object.insert(format!("zz{n}"), json!(1));
            }
            return;
        }
        let name = self.word().to_owned();
        let value = self.value().unwrap_or_else(|| json!("a"));
        object.insert(name, value);
    }

    /// The value a member's shape stands for; `None` for a plain one.
    fn value(&mut self) -> Option<Value> {
        let mut object = Map::new();
        if self.eat(":") {
            let kind = self.word();
            if kind == "null" {
                return Some(Value::Null);
            }
            object.insert("type".into(), json!(client_word(kind)));
        } else if self.eat("[") {
            return Some(json!(self.items()));
        } else if !self.rest.starts_with(['{', '(']) {
            return None;
        }
        self.body(&mut object);
        Some(Value::Object(object))
    }

    fn range(&mut self) -> Option<&'t str> {
        self.eat("~").then(|| {
            let end = self.rest.find([' ', '\n']).unwrap_or(self.rest.len());
            let (range, rest) = self.rest.split_at(end);
            self.rest = rest;
            range
        })
    }
}

fn plain_value(json_type: &str) -> Option<Value> {
    Some(match json_type {
        "null" => Value::Null,
        "boolean" => json!(true),
        "number" => json!(1),
        "string" => json!("a"),
        "array" => json!([]),
        "object" => json!({}),
        _ => return None,
    })
}

fn client_word(word: &str) -> &str {
    if word == "other" { UNLISTED } else { word }
}

/// `value` made as large as `range` says, through a member the outline does
/// not show.
fn sized(value: &Value, range: &str, member: &str) -> Value {
    [0, 1, 256, 1 << 10, 4 << 10, 16 << 10, 64 << 10, 256 << 10]
        .into_iter()
        .map(|fill| {
            let mut value = value.clone();
            let filler = json!("a".repeat(fill));
            match &mut value {
                Value::Object(members) if fill > 0 => {
                    members.insert(member.to_owned(), filler);
                }
                Value::String(_) => value = filler,
                _ => {}
            }
            value
        })
        .find(|value| size_range(size_of(value)) == range)
        .unwrap_or_else(|| panic!("no {range} for {value}"))
}

/// The settings of one `- type: name name` line.
fn read_settings(line: &str, request: &mut Map<String, Value>) {
    let (json_type, names) = line.split_once(": ").expect("a type");
    if json_type == "unnamed" {
        for n in 0..names.parse().expect("a count") {
            request.insert(format!("{n} zz"), json!(1));
        }
        return;
    }
    let mut reader = Reader { rest: names };
    while !reader.rest.is_empty() {
        let name = reader.word().to_owned();
        let plain = plain_value(json_type).expect("a JSON type");
        let value = reader.value().unwrap_or(plain);
        let value = match reader.range() {
            Some(range) => sized(&value, range, "name"),
            None => value,
        };
        request.insert(name, value);
        reader.eat(" ");
    }
}

/// The tools of one `- tool-1 to tool-3 kind ...` line.
fn read_tools(line: &str, dialect: IngressDialect) -> Vec<Value> {
    let number = |label: &str| -> usize {
        let digits = label.rsplit('-').next().expect("a number");
        digits.parse().expect("a number")
    };
    let (first, rest) = line.split_once(' ').expect("a tool");
    let (last, rest) = match rest.strip_prefix("to ") {
        Some(rest) => rest.split_once(' ').expect("a tool"),
        None => (first, rest),
    };
    let mut reader = Reader { rest };
    let kind = reader.word();
    let mut members = Map::new();
    for (label, name) in [
        (" description", "description"),
        (
            " schema",
            if dialect == Anthropic {
                "input_schema"
            } else {
                "parameters"
            },
        ),
    ] {
        if reader.eat(label) {
            let empty = if name == "description" {
                json!("")
            } else {
                json!({})
            };
            let range = reader.range().expect("a size");
            members.insert(name.into(), sized(&empty, range, "title"));
        }
    }
    reader.eat(" ");
    reader.body(&mut members);
    let mut tool = Map::new();
    if dialect == Chat && ["function", "custom"].contains(&kind) {
        tool.insert(kind.into(), Value::Object(members));
    } else {
        tool = members;
    }
    if kind != "untyped" {
        tool.insert("type".into(), json!(client_word(kind)));
    }
    vec![Value::Object(tool); number(last) + 1 - number(first)]
}

/// The numbers of the order, repeats written out.
fn read_order(lines: &[&str]) -> Vec<usize> {
    let joined = lines.join(" ");
    let mut reader = Reader { rest: &joined };
    let mut order = Vec::new();
    while !reader.rest.is_empty() {
        let (group, times) = if reader.eat("(") {
            let mut group = vec![reader.count()];
            while reader.eat(" ") {
                group.push(reader.count());
            }
            assert!(reader.eat(")x"), "{:?}", reader.rest);
            (group, reader.count())
        } else {
            let token = reader.word();
            let (number, times) = token.split_once('x').unwrap_or((token, "1"));
            let number = number.parse().expect("a number");
            (vec![number], times.parse().expect("a count"))
        };
        for _ in 0..times {
            order.extend(&group);
        }
        reader.eat(" ");
    }
    order
}

/// The items of a `- ` line under `system` or of a numbered shape.
fn read_elements(text: &str, is_message: bool) -> Vec<Value> {
    let mut reader = Reader { rest: text };
    let element = reader.element(is_message);
    let element = match reader.range() {
        Some(range) => sized(&element, range, "text"),
        None => element,
    };
    let times = if reader.eat(" x") { reader.count() } else { 1 };
    vec![element; times]
}

/// A request with the structure `text` describes, written from it alone.
fn synthetic_body(text: &str, dialect: IngressDialect) -> String {
    let mut request = Map::new();
    let mut lists: Vec<(String, Vec<Value>)> = Vec::new();
    let mut lines = text.lines();
    let mut body_range = "";
    while let Some(line) = lines.next() {
        if line == "order" {
            let order = read_order(&lines.by_ref().collect::<Vec<_>>());
            let (_, shapes) = lists.last_mut().expect("the shapes");
            *shapes = order
                .iter()
                .filter_map(|n| shapes.get(n - 1).cloned())
                .collect();
        } else if let Some(item) = line.strip_prefix("- ") {
            match lists.last_mut() {
                None => read_settings(item, &mut request),
                Some(_) if item.starts_with("kinds: ") => {}
                Some((name, items)) => items.extend(match name.as_str() {
                    "system" => read_elements(item, false),
                    "tools" | "functions" => read_tools(item, dialect),
                    _ => {
                        let (_, shape) = item.split_once(' ').expect("a numbered shape");
                        let is_role = |role| shape.starts_with(role);
                        let is_message = dialect != Responses
                            || ["user", "assistant", "system", "developer"]
                                .iter()
                                .any(is_role);
                        read_elements(shape, is_message)
                    }
                }),
            }
        } else if let Some((name, value)) = line.split_once(": ") {
            match name {
                "format" => {}
                "body" => body_range = value,
                _ => lists.push((name.to_owned(), Vec::new())),
            }
        }
    }
    request.extend(lists.into_iter().map(|(name, items)| (name, json!(items))));
    let mut body = Value::Object(request).to_string();
    while size_range(body.len()) != body_range {
        assert!(body.len() < super::MAX_OUTLINE_BODY_LEN, "no {body_range}");
        body.push(' ');
    }
    body
}

#[test]
fn a_request_written_from_an_outline_has_the_same_outline() {
    let rows = [
        ("anthropic", Anthropic, body_of(Anthropic)),
        ("chat", Chat, body_of(Chat)),
        ("responses", Responses, body_of(Responses)),
        ("session", Anthropic, ordinary_session()),
    ];
    for (name, dialect, body) in rows {
        let made = outline(body.to_string().as_bytes(), dialect).expect("an outline");

        let synthetic = synthetic_body(made.as_str(), dialect);
        let again = outline(synthetic.as_bytes(), dialect).expect("an outline");

        assert_ne!(synthetic, body.to_string(), "row {name}");
        assert_eq!(again.as_str(), made.as_str(), "row {name}");
    }
}
