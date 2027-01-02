//! Lays the shapes of a request out as lines and cuts whole lines until the
//! text fits.

use std::collections::{BTreeMap, HashMap, VecDeque};

use serde_json::{Map, Value};

use super::super::lane::IngressDialect;
use super::MAX_OUTLINE_LEN;
use super::shape::{json_type, list_of, message, runs, setting, size_range, tool, tool_kind};

/// First line of every outline. The number changes when the text's form does.
const TITLE: &str = "request outline v1";

/// Width past which a line of names or of the order is continued on the next.
const WRAP_WIDTH: usize = 72;

/// Most kinds a tool section totals.
const MAX_KINDS: usize = 8;

/// Longest group of messages the order looks for repeats of.
const MAX_PERIOD: usize = 8;

/// One line and how many things it stands for.
struct Line {
    text: String,
    items: usize,
}

/// Lines under a heading that stays whole. `floor` is the room the lines keep
/// when a section that is cut later needs space.
struct Section {
    heading: String,
    lines: Vec<Line>,
    noun: &'static str,
    floor: usize,
    keeps_ends: bool,
}

impl Section {
    const fn new(heading: String, lines: Vec<Line>, noun: &'static str, floor: usize) -> Self {
        Self {
            heading,
            lines,
            noun,
            floor,
            keeps_ends: false,
        }
    }

    fn lines_len(&self) -> usize {
        self.lines
            .iter()
            .fold(0, |sum, line| line_len(&line.text).saturating_add(sum))
    }

    fn len(&self) -> usize {
        self.heading.len().saturating_add(self.lines_len())
    }

    /// Replaces lines by a note of what they stood for, so that the lines
    /// take at most `room` bytes: the last ones, or the middle ones where the
    /// ends matter.
    fn cut_to(&mut self, room: usize) {
        if self.lines_len() <= room {
            return;
        }
        let total = self
            .lines
            .iter()
            .fold(0_usize, |sum, line| sum.saturating_add(line.items));
        let mut left = room.saturating_sub(line_len(&cut_note(total, self.noun)));
        let mut middle = VecDeque::from(std::mem::take(&mut self.lines));
        let mut head = Vec::new();
        let mut tail = Vec::new();
        loop {
            let from_end = self.keeps_ends && tail.len() < head.len();
            let next = if from_end {
                middle.pop_back()
            } else {
                middle.pop_front()
            };
            let Some(line) = next else { break };
            let Some(rest) = left.checked_sub(line_len(&line.text)) else {
                middle.push_front(line);
                break;
            };
            left = rest;
            if from_end {
                tail.push(line);
            } else {
                head.push(line);
            }
        }
        let items = middle
            .iter()
            .fold(0_usize, |sum, line| sum.saturating_add(line.items));
        head.push(Line {
            text: cut_note(items, self.noun),
            items,
        });
        head.extend(tail.into_iter().rev());
        self.lines = head;
    }
}

fn cut_note(items: usize, noun: &str) -> String {
    format!("[{items} {noun} cut]")
}

const fn line_len(text: &str) -> usize {
    text.len().saturating_add(1)
}

/// The outline of `request`, whose body has `body_len` bytes.
pub fn text_of(request: &Map<String, Value>, body_len: usize, dialect: IngressDialect) -> String {
    let title = format!(
        "{TITLE}\nformat: {}\nbody: {}\n",
        dialect.label(),
        size_range(body_len)
    );
    let messages = if dialect == IngressDialect::Responses {
        "input"
    } else {
        "messages"
    };
    let list = |name: &str| request.get(name).and_then(Value::as_array);
    let is_apart = |name: &str| {
        [messages, "system", "tools", "functions"].contains(&name) && list(name).is_some()
    };
    let (shapes, order) = conversation(messages, list(messages));
    let mut sections = [
        settings(request, is_apart),
        system(list("system")),
        tools("tools", "tool", list("tools")),
        tools("functions", "function", list("functions")),
        shapes,
        order,
    ];
    fit(&mut sections, MAX_OUTLINE_LEN.saturating_sub(title.len()));
    let mut text = title;
    for section in &sections {
        text.push_str(&section.heading);
        for line in &section.lines {
            text.push_str(&line.text);
            text.push('\n');
        }
    }
    text
}

/// Cuts from the last section to the first, each only as far as the others
/// need: the order, then the tools, then the shapes and the rest.
fn fit(sections: &mut [Section; 6], limit: usize) {
    let [settings, system, tools, functions, shapes, order] = sections;
    let mut cuttable = [order, functions, tools, shapes, system, settings];
    let mut total = cuttable
        .iter()
        .fold(0_usize, |sum, section| sum.saturating_add(section.len()));
    for section in &mut cuttable {
        if total <= limit {
            return;
        }
        let before = section.lines_len();
        let others = total.saturating_sub(before);
        section.cut_to(limit.saturating_sub(others).max(section.floor));
        total = others.saturating_add(section.lines_len());
    }
}

fn settings(request: &Map<String, Value>, is_apart: impl Fn(&str) -> bool) -> Section {
    let mut by_type: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
    let mut unnamed = 0_usize;
    for (name, value) in request.iter().filter(|(name, _)| !is_apart(name)) {
        match setting(name, value) {
            Some(shown) => by_type.entry(json_type(value)).or_default().push(shown),
            None => unnamed = unnamed.saturating_add(1),
        }
    }
    let mut lines = Vec::new();
    for (kind, mut names) in by_type {
        names.sort_unstable();
        let names = names.into_iter().map(|name| (name, 1));
        lines.extend(wrapped(&format!("- {kind}:"), names));
    }
    if unnamed > 0 {
        lines.push(Line {
            text: format!("- unnamed: {unnamed}"),
            items: unnamed,
        });
    }
    let heading = if lines.is_empty() { "" } else { "settings\n" };
    Section::new(heading.to_owned(), lines, "settings", 1000)
}

/// `tokens` behind `prefix`, on as many lines as the width asks for.
fn wrapped(prefix: &str, tokens: impl IntoIterator<Item = (String, usize)>) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    for (token, items) in tokens {
        let fits = |line: &&mut Line| line.text.len().saturating_add(token.len()) < WRAP_WIDTH;
        if let Some(line) = lines.last_mut().filter(fits) {
            line.text.push(' ');
            line.text.push_str(&token);
            line.items = line.items.saturating_add(items);
        } else {
            let text = match prefix {
                "" => token,
                _ => format!("{prefix} {token}"),
            };
            lines.push(Line { text, items });
        }
    }
    lines
}

fn system(blocks: Option<&Vec<Value>>) -> Section {
    let Some(blocks) = blocks else {
        return Section::new(String::new(), Vec::new(), "system blocks", 0);
    };
    let lines = runs(blocks.iter().map(|block| message("system", block)))
        .into_iter()
        .map(|run| Line {
            text: format!("- {}", list_of(std::slice::from_ref(&run), 1)),
            items: run.1,
        })
        .collect();
    let heading = format!("system: {}\n", blocks.len());
    Section::new(heading, lines, "system blocks", 400)
}

fn tools(list: &'static str, label: &str, tools: Option<&Vec<Value>>) -> Section {
    let Some(tools) = tools else {
        return Section::new(String::new(), Vec::new(), list, 0);
    };
    let kinds: Vec<&'static str> = tools.iter().map(tool_kind).collect();
    let mut heading = format!("{list}: {}\n", tools.len());
    if !tools.is_empty() {
        let kinds = list_of(&totals(kinds.iter().copied()), MAX_KINDS);
        heading.push_str(&format!("- kinds: {kinds}\n"));
    }
    let mut first = 1_usize;
    let mut lines = Vec::new();
    let shapes = tools
        .iter()
        .zip(kinds)
        .map(|(declared, kind)| tool(list, kind, declared));
    for (shape, items) in runs(shapes) {
        let next = first.saturating_add(items);
        let numbers = match items {
            1 => format!("{label}-{first}"),
            _ => format!("{label}-{first} to {label}-{}", next.saturating_sub(1)),
        };
        lines.push(Line {
            text: format!("- {numbers} {shape}"),
            items,
        });
        first = next;
    }
    Section::new(heading, lines, list, 120)
}

/// Each word with how often it occurs, in order of first use.
fn totals(items: impl IntoIterator<Item = &'static str>) -> Vec<(&'static str, usize)> {
    let mut totals: Vec<(&'static str, usize)> = Vec::new();
    for item in items {
        match totals.iter_mut().find(|(known, _)| *known == item) {
            Some((_, count)) => *count = count.saturating_add(1),
            None => totals.push((item, 1)),
        }
    }
    totals
}

/// The distinct shapes of the messages, numbered, and the order they come in.
fn conversation(list: &'static str, messages: Option<&Vec<Value>>) -> (Section, Section) {
    let mut numbers: HashMap<String, usize> = HashMap::new();
    let mut lines = Vec::new();
    let mut order = Vec::new();
    for sent in messages.into_iter().flatten() {
        let shape = message(list, sent);
        let next = numbers.len().saturating_add(1);
        let number = *numbers.entry(shape).or_insert_with_key(|shape| {
            lines.push(Line {
                text: format!("- {next} {shape}"),
                items: 1,
            });
            next
        });
        order.push(number);
    }
    let heading = messages.map_or_else(String::new, |sent| format!("{list}: {}\n", sent.len()));
    let shapes = Section::new(heading, lines, "shapes", 1000);
    let heading = if order.is_empty() { "" } else { "order\n" };
    let lines = wrapped("", compressed(&order));
    let mut order = Section::new(heading.to_owned(), lines, "messages", 200);
    order.keeps_ends = true;
    (shapes, order)
}

/// Bytes of `numbers` with a space between them.
fn numbers_len(numbers: &[usize]) -> usize {
    numbers.iter().fold(0_usize, |sum, number| {
        let digits = number.checked_ilog10().unwrap_or(0) as usize;
        sum.saturating_add(digits).saturating_add(2)
    })
}

/// `order` as tokens, each with the messages it stands for. A group of up to
/// [`MAX_PERIOD`] numbers that repeats is written once, with a count, where
/// that is shorter.
fn compressed(order: &[usize]) -> Vec<(String, usize)> {
    let mut tokens = Vec::new();
    let mut rest = order;
    while !rest.is_empty() {
        let (token, items) = best_repeat(rest).unwrap_or_else(|| {
            let number = rest.first().copied().unwrap_or_default();
            (number.to_string(), 1)
        });
        tokens.push((token, items));
        rest = rest.get(items..).unwrap_or_default();
    }
    tokens
}

/// The repeat at the start of `order` that saves the most.
fn best_repeat(order: &[usize]) -> Option<(String, usize)> {
    let mut best: Option<(usize, usize, usize)> = None;
    for period in 1..=MAX_PERIOD {
        let Some(group) = order.get(..period) else {
            break;
        };
        let times = order
            .chunks_exact(period)
            .take_while(|chunk| *chunk == group)
            .count();
        let once = numbers_len(group);
        let brackets = if period == 1 { 0 } else { 2 };
        let count = numbers_len(&[times]);
        let saved = once
            .saturating_mul(times.saturating_sub(1))
            .saturating_sub(count.saturating_add(brackets));
        if times > 1 && saved > best.map_or(0, |(saved, _, _)| saved) {
            best = Some((saved, period, times));
        }
    }
    let (_, period, times) = best?;
    let group = order
        .get(..period)?
        .iter()
        .map(usize::to_string)
        .collect::<Vec<_>>()
        .join(" ");
    let token = match period {
        1 => format!("{group}x{times}"),
        _ => format!("({group})x{times}"),
    };
    Some((token, period.saturating_mul(times)))
}
