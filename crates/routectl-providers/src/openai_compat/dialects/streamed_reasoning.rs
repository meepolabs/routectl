//! What the reasoning lifts of one stream share between its chunks, and the
//! rule that shows a client once what a host sends twice: as plain
//! `reasoning` and as `reasoning_details` of its own.

use std::borrow::Cow;
use std::collections::BTreeMap;

use routectl_core::wire_check::IngressDialect;
use routectl_core::{
    ReasoningDetail, ReasoningDetailKind, RequestProvenance, is_redacted_claude_thinking,
    renders_reasoning_format, shown_reasoning_text, signed_claude_thinking,
};
use serde::Deserialize as _;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::super::MAX_STREAM_CHOICES;
use super::super::dialect::reads_typed_reasoning_only;
use super::util::is_unsigned_text_entry;

/// Where the indexes of joined runs start, away from those a host gives its
/// own entries: a stream render joins neighbouring text of one index into one
/// block, and a host's signature must not end up on lifted text.
const RUN_INDEX_BASE: u32 = 1 << 31;

/// Per-stream state of the reasoning lifts, owned by the streaming caller.
///
/// Runs are joined and repeats left out for a client that is shown typed
/// reasoning alone. Any other client reads the plain member too, so each
/// delta is lifted under an id of its own and the next index, and the host's
/// entries stay as sent.
#[derive(Debug, Default)]
pub struct StreamedReasoning {
    client: RequestProvenance,
    next_index: u32,
    choices: BTreeMap<u32, ChoiceReasoning>,
}

#[derive(Debug, Default)]
struct ChoiceReasoning {
    /// The open run: the id and index its deltas share.
    run: Option<(String, u32)>,
    shown: ShownOnce,
    /// The reply holds a redacted Claude entry, so a Responses client is
    /// shown none of its Claude entries.
    claude_withheld: bool,
    /// Plain text left out as a repeat of entries that are withheld now.
    owed: String,
    items: ItemsSent,
}

/// What the Responses render has sent of a choice, as far as it decides
/// whether a redacted Claude entry still withholds the signed ones. The render
/// holds a signed entry's item back until another item opens.
#[derive(Debug, Default)]
struct ItemsSent {
    open: Option<OpenItem>,
    claude_held: bool,
    claude_sent: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum OpenItem {
    Answer,
    Reasoning(Option<String>),
}

impl ItemsSent {
    fn open(&mut self, item: OpenItem) {
        if self.open.as_ref() != Some(&item) {
            self.claude_sent |= std::mem::take(&mut self.claude_held);
            self.open = Some(item);
        }
    }
}

/// The two places a host puts the same reasoning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    Plain,
    Details,
}

/// The text shown from one form, and how far the other has repeated it.
#[derive(Debug, Default)]
struct ShownOnce {
    form: Option<Form>,
    text: String,
    /// How much of `text` the other form has repeated. That part was left
    /// out, so it stays here: until the repeat is whole, the other form may
    /// still turn out to say something else.
    repeated: usize,
}

/// What a client was not shown yet when a text came in.
struct Unshown {
    /// Text of the same form left out before as a repeat that was none.
    before: String,
    /// Where the part of the text itself starts.
    start: usize,
}

impl ShownOnce {
    /// What of `text`, sent as `form`, was not shown yet. Text that does not
    /// go on where its form stands in the other is new, and so is what was
    /// left out before it, unless that was a whole repeat.
    fn new_from(&mut self, form: Form, text: &str) -> Unshown {
        let mut unshown = Unshown {
            before: String::new(),
            start: 0,
        };
        if text.is_empty() {
            return unshown;
        }
        let kept = &self.text[self.repeated..];
        if self.form == Some(form) {
            self.text.push_str(text);
            return unshown;
        }
        if !kept.is_empty() {
            if kept.starts_with(text) {
                self.repeated += text.len();
                unshown.start = text.len();
                return unshown;
            }
            if text.starts_with(kept) {
                unshown.start = kept.len();
            } else {
                unshown.before = self.text[..self.repeated].to_owned();
            }
        }
        self.form = Some(form);
        self.text.clear();
        self.text.push_str(&unshown.before);
        self.text.push_str(&text[unshown.start..]);
        self.repeated = 0;
        unshown
    }

    /// Forget the text of the host's entries, which the client is not shown
    /// after all, and return the plain text that was left out for it.
    fn withdraw_details(&mut self) -> String {
        if self.form != Some(Form::Details) {
            return String::new();
        }
        let mut withdrawn = std::mem::take(self);
        withdrawn.text.truncate(withdrawn.repeated);
        withdrawn.text
    }
}

/// The part of `plain` that `details`, the host's own entries of a whole
/// message, do not already show `client`, which reads typed reasoning alone.
pub(in crate::openai_compat) fn unshown_plain<'t>(
    plain: &'t str,
    details: &[ReasoningDetail],
    client: RequestProvenance,
) -> &'t str {
    let client = dialect_of(client);
    let claude_withheld = details
        .iter()
        .any(|detail| is_redacted_claude_thinking(&detail.kind, detail.format.as_deref()));
    let mut shown = ShownOnce::default();
    for detail in details {
        let format = detail.format.as_deref();
        let text = shown_text(
            client,
            &detail.kind,
            format,
            &detail.payload,
            claude_withheld,
        );
        if let Some(text) = text {
            shown.new_from(Form::Details, text);
        }
    }
    &plain[shown.new_from(Form::Plain, plain).start..]
}

/// The non-empty text a host's entry shows `client`.
fn shown_text<'p>(
    client: IngressDialect,
    kind: &ReasoningDetailKind,
    format: Option<&str>,
    payload: &'p Value,
    claude_withheld: bool,
) -> Option<&'p str> {
    shown_reasoning_text(client, kind, format, payload, claude_withheld)
        .filter(|text| !text.is_empty())
}

fn entry_kind(entry: &Value) -> Option<ReasoningDetailKind> {
    ReasoningDetailKind::deserialize(entry.get("type")?).ok()
}

/// The format `client` reads. A library caller reads every member, as a Chat
/// client does.
fn dialect_of(client: RequestProvenance) -> IngressDialect {
    IngressDialect::of_provenance(client).unwrap_or(IngressDialect::Chat)
}

/// Move the index of a host's entry out of the range of the lifted runs. Only
/// the renders read it, to tell blocks apart; no client is shown it.
fn leave_run_indexes(entry: &mut Value) {
    let index = entry.get("index").and_then(Value::as_u64);
    if let Some(index) = index.and_then(|index| u32::try_from(index).ok())
        && index >= RUN_INDEX_BASE
    {
        entry["index"] = Value::from(index - RUN_INDEX_BASE);
    }
}

impl ChoiceReasoning {
    /// Note a Claude entry a Responses client gets as an item of its own, or a
    /// redacted one. That client is shown no Claude entry after a redacted one
    /// unless an item already went out, so plain text left out for one is owed.
    fn note_claude(
        &mut self,
        client: IngressDialect,
        kind: &ReasoningDetailKind,
        format: Option<&str>,
        entry: &Value,
    ) {
        if client != IngressDialect::Responses || self.claude_withheld {
            return;
        }
        if signed_claude_thinking(kind, format, entry).is_some() {
            self.items.claude_held = true;
        } else if is_redacted_claude_thinking(kind, format) && !self.items.claude_sent {
            self.claude_withheld = true;
            self.owed = self.shown.withdraw_details();
        }
    }
}

impl StreamedReasoning {
    /// State for the stream of a reply to `client`.
    pub(in crate::openai_compat) fn for_client(client: RequestProvenance) -> Self {
        Self {
            client,
            ..Self::default()
        }
    }

    /// State whose next block takes `index`.
    pub(in crate::openai_compat) fn starting_at(index: u32) -> Self {
        Self {
            next_index: index,
            ..Self::default()
        }
    }

    pub(in crate::openai_compat) const fn next_index(&self) -> u32 {
        self.next_index
    }

    /// The index of a new block. Saturates, so a stream of 4B+ blocks stays
    /// on the last index rather than panicking on overflow.
    const fn take_index(&mut self) -> u32 {
        let index = self.next_index;
        self.next_index = index.saturating_add(1);
        index
    }

    /// Take out of the host's plain entries in `delta` the text that `choice`
    /// was already shown from `reasoning`. An entry that holds anything else
    /// stays as sent, whatever it repeats; text owed before it goes in an
    /// entry of its own, tagged `format_tag`.
    pub(super) fn dedupe_details(
        &mut self,
        choice: u32,
        delta: &mut Map<String, Value>,
        format_tag: &str,
    ) {
        if !reads_typed_reasoning_only(self.client) {
            return;
        }
        let Some(Value::Array(entries)) = delta.get_mut("reasoning_details") else {
            return;
        };
        let client = dialect_of(self.client);
        for mut entry in std::mem::take(entries) {
            leave_run_indexes(&mut entry);
            let before_index = RUN_INDEX_BASE.saturating_add(self.next_index);
            let Some(state) = self.choice(choice) else {
                entries.push(entry);
                continue;
            };
            let kind = entry_kind(&entry);
            let format = entry.get("format").and_then(Value::as_str);
            if let Some(kind) = &kind {
                state.note_claude(client, kind, format, &entry);
            }
            let is_rendered = renders_reasoning_format(client, format);
            let withheld = state.claude_withheld;
            let text = kind
                .as_ref()
                .and_then(|kind| shown_text(client, kind, format, &entry, withheld));
            if let Some(text) = text {
                let unshown = state.shown.new_from(Form::Details, text);
                if !is_unsigned_text_entry(&entry) {
                    if !unshown.before.is_empty() {
                        let id = Uuid::new_v4().to_string();
                        state.items.open(OpenItem::Reasoning(Some(id.clone())));
                        entries.push(json!({"type": "reasoning.text", "id": id,
                                            "format": format_tag, "index": before_index,
                                            "text": unshown.before}));
                        self.take_index();
                    }
                } else if unshown.start == text.len() {
                    continue;
                } else if unshown.start > 0 || !unshown.before.is_empty() {
                    let rest = unshown.before + &text[unshown.start..];
                    entry["text"] = Value::String(rest);
                }
            }
            if is_rendered && let Some(state) = self.choice(choice) {
                // The host's entry stands between two parts of the lifted text.
                state.run = None;
                let id = entry.get("id").and_then(Value::as_str);
                state.items.open(OpenItem::Reasoning(id.map(str::to_owned)));
            }
            entries.push(entry);
        }
    }

    /// What of `text`, the plain reasoning of one delta of `choice`, was not
    /// shown yet, with the id and index it is lifted under: those of the open
    /// run, or of a new one. `None` when all of it was shown.
    pub(super) fn lift<'t>(
        &mut self,
        choice: u32,
        text: &'t str,
    ) -> Option<(Cow<'t, str>, String, u32)> {
        if !reads_typed_reasoning_only(self.client) {
            let id = Uuid::new_v4().to_string();
            return (!text.is_empty()).then(|| (Cow::Borrowed(text), id, self.take_index()));
        }
        let state = self.choice(choice)?;
        let owed = std::mem::take(&mut state.owed);
        if !owed.is_empty() {
            state.shown.new_from(Form::Plain, &owed);
        }
        let unshown = state.shown.new_from(Form::Plain, text);
        let before = owed + &unshown.before;
        let rest = &text[unshown.start..];
        let lifted = if before.is_empty() {
            Cow::Borrowed(rest)
        } else {
            Cow::Owned(before + rest)
        };
        if lifted.is_empty() {
            return None;
        }
        if let Some((id, index)) = &state.run {
            return Some((lifted, id.clone(), *index));
        }
        let index = RUN_INDEX_BASE.saturating_add(self.take_index());
        let id = Uuid::new_v4().to_string();
        let state = self.choice(choice)?;
        state.run = Some((id.clone(), index));
        state.items.open(OpenItem::Reasoning(Some(id.clone())));
        Some((lifted, id, index))
    }

    /// End the open run of `choice`: its answer goes on, so reasoning after
    /// this point is a block of its own. What was shown stays known, since a
    /// host may repeat its reasoning after the answer.
    pub(super) fn end_run(&mut self, choice: u32) {
        if let Some(state) = self.choices.get_mut(&choice) {
            state.run = None;
        }
    }

    /// Note that a delta of `choice` holds text of the answer, which goes out
    /// at once. A call does not: the Responses render sends those at the end.
    pub(super) fn note_answer_text(&mut self, choice: u32) {
        if let Some(state) = self.choice(choice) {
            state.items.open(OpenItem::Answer);
        }
    }

    /// The state of `choice`, or `None` past the most choices a stream keeps
    /// state for.
    fn choice(&mut self, choice: u32) -> Option<&mut ChoiceReasoning> {
        ((choice as usize) < MAX_STREAM_CHOICES).then(|| self.choices.entry(choice).or_default())
    }
}
