//! Conversion of a provider-run web search between Claude's format and
//! OpenAI Responses: the tool, the choice that forces it, the item a reply
//! carries, and the ids of the blocks made here. A Chat client's search option
//! becomes the tool of either.
//!
//! Pure functions over the canonical request and the upstream's JSON. The
//! egress that calls them decides which client and target they apply to, and
//! counts and logs what they report as lost. A query, an address and a title
//! are upstream or client text: nothing here logs one.

#[cfg(feature = "anthropic-api")]
use routectl_core::{ChatRequest, ContentPart, MessageContent};

use serde_json::{Map, Value, json};

#[cfg(feature = "openai-responses")]
pub use responses::{
    ChatSources, ConvertedReply, ConvertedSearch, convert_chat_option, convert_request,
    counts_as_search, has_url_citation,
};

#[cfg(feature = "anthropic-api")]
pub use claude::{
    ClaudeSearches, convert_for_claude, converted_search_ran, sends_claude_search, take_citations,
    thinking_places,
};

/// How the id of every Claude-format search block made here starts. Claude
/// mints `srvtoolu_` ids too, so only the rest tells the two apart.
const OWN_ID_PREFIX: &str = "srvtoolu_routectl_";

/// The OpenAI Responses search tool with the settings the Chat option `option`
/// shares with it, and whether another was left out. The location is nested
/// there and flat here. A `null` and an empty location set nothing.
fn responses_tool(option: &Map<String, Value>) -> (Map<String, Value>, bool) {
    let mut tool = Map::from_iter([("type".to_owned(), json!("web_search"))]);
    let mut is_lost = false;
    for (key, value) in option.iter().filter(|(_, value)| !value.is_null()) {
        match (key.as_str(), value) {
            ("search_context_size", Value::String(_)) => {
                tool.insert(key.clone(), value.clone());
            }
            ("user_location", Value::Object(nested)) => {
                let (location, is_cut) = flat_location(nested);
                is_lost |= is_cut;
                if !location.is_empty() {
                    tool.insert(key.clone(), Value::Object(location));
                }
            }
            _ => is_lost = true,
        }
    }
    (tool, is_lost)
}

/// The place in `nested`, a Chat option's location, with its members beside its
/// type; empty when it names none.
fn flat_location(nested: &Map<String, Value>) -> (Map<String, Value>, bool) {
    const KIND: &str = "approximate";
    let has_kind = |kind: &Value| kind.is_null() || kind == KIND;
    let place = nested.get(KIND).filter(|place| !place.is_null());
    let is_readable = nested.get("type").is_none_or(has_kind) && place.is_none_or(Value::is_object);
    if !is_readable {
        return (Map::new(), true);
    }
    let known = |key: &str| matches!(key, "city" | "country" | "region" | "timezone");
    let stated = |(_, value): &(&String, &Value)| !value.is_null();
    let named = place.and_then(Value::as_object).into_iter().flatten();
    let (kept, lost): (Vec<_>, Vec<_>) = named
        .filter(stated)
        .partition(|(key, value)| known(key) && value.is_string());
    let is_lost = !lost.is_empty() || nested.keys().any(|key| key != "type" && key != KIND);
    if kept.is_empty() {
        return (Map::new(), is_lost);
    }
    let members = kept.into_iter().map(|(key, v)| (key.clone(), v.clone()));
    let kind = ("type".to_owned(), json!(KIND));
    (members.chain([kind]).collect(), is_lost)
}

/// A source as a Chat reply names it: a page, and the characters of the
/// message's text it stands for, the end not included.
fn chat_source(url: &str, title: &str, start: usize, end: usize) -> Value {
    json!({"type": "url_citation", "url_citation": {
        "url": url, "title": title, "start_index": start, "end_index": end}})
}

/// Whether `part` is a search block made here from another provider's reply.
/// Claude refuses a request that holds a search result without its own
/// encrypted copy, so no Claude-format body carries one. The id alone
/// decides: Claude's own failed and empty results have no such copy either.
#[cfg(feature = "anthropic-api")]
pub fn is_own_block(part: &ContentPart) -> bool {
    let ContentPart::Other { extras, .. } = part else {
        return false;
    };
    ["id", "tool_use_id"]
        .iter()
        .filter_map(|key| extras.get(*key)?.as_str())
        .any(|id| id.starts_with(OWN_ID_PREFIX))
}

/// Declare every block of `req` that [`is_own_block`] names removed, at the
/// index the client wrote it, and return whether there was one.
#[cfg(feature = "anthropic-api")]
pub fn declare_own_blocks_left_out(req: &ChatRequest) -> bool {
    let tap = crate::wire_declare::tap(req);
    let mut found = false;
    for (index, msg) in req.messages.iter().enumerate() {
        let MessageContent::Parts(parts) = &msg.content else {
            continue;
        };
        for (block, _) in parts.iter().enumerate().filter(|(_, p)| is_own_block(p)) {
            found = true;
            if let Some(tap) = tap
                && let Some(client) = crate::wire_declare::client_message_index(req, index)
            {
                crate::wire_declare::declare(
                    tap,
                    routectl_core::wire_check::EditSite::DialectFieldStrip,
                    format!("/messages/{client}/content/{block}"),
                    routectl_core::wire_check::EditKind::Remove,
                );
            }
        }
    }
    found
}

/// Claude's format to and from OpenAI Responses, for a Messages client.
#[cfg(feature = "openai-responses")]
mod responses {
    use std::collections::btree_map::Entry;
    use std::collections::{BTreeMap, HashMap};

    use routectl_core::tool_def::{chat_search_option, is_claude_search_type, offered_chat_search};
    use routectl_core::{ChatRequest, ToolDef};
    use serde_json::{Map, Value, json};
    use sha2::{Digest, Sha256};

    use super::{OWN_ID_PREFIX, chat_source, responses_tool};

    /// Most bytes of query and results one converted search holds, and all
    /// searches of one reply together: the limits the Messages parser holds a
    /// block it does not model to. The sources of one text part, and of one
    /// reply, for a Chat client are held to the same two.
    const MAX_BYTES_PER_SEARCH: usize = 256 * 1024;
    const MAX_BYTES_PER_REPLY: usize = 4 * 1024 * 1024;

    /// Most text parts of one reply whose place is kept.
    const MAX_FOLLOWED_PARTS: usize = 4096;

    /// What a result holds beside its address and its title.
    const RESULT_FRAME: &str = r#"{"type":"web_search_result","url":,"title":}"#;

    /// Most characters of an upstream item id kept in an own id.
    const MAX_ITEM_ID_CHARS: usize = 64;

    /// The members of Claude's search tool that need no counterpart or have
    /// one. `max_uses` is reported on its own.
    const MATCHED_TOOL_MEMBERS: &[&str] = &[
        "type",
        "name",
        "cache_control",
        "max_uses",
        "allowed_domains",
        "blocked_domains",
        "user_location",
    ];

    /// A client's request with its search tools in OpenAI's form.
    pub struct ConvertedSearch {
        /// The request to read the tools from; nothing else in it changed.
        pub request: ChatRequest,
        /// The choice that forces the search, when the client's names it.
        pub choice: Option<Value>,
        /// The client's limit on searches.
        pub max_uses: Option<Value>,
        /// Whether one search is all the tools that are no client function.
        pub is_only_builtin: bool,
        /// Whether a tool held a member OpenAI's search has none for.
        pub lost_member: bool,
    }

    /// Convert the search a Chat client's option offers; `None` when `req`
    /// offers none by it.
    pub fn convert_chat_option(req: &ChatRequest) -> Option<ConvertedSearch> {
        let (search, lost_member) = responses_tool(offered_chat_search(req)?);
        let search = ToolDef::Other(Value::Object(search));
        let converted = req.tools.iter().flatten().map(|td| {
            let is_option = chat_search_option(req, td).is_some();
            if is_option { &search } else { td }.clone()
        });
        Some(ConvertedSearch {
            choice: None,
            max_uses: None,
            is_only_builtin: false,
            lost_member,
            request: ChatRequest {
                tools: Some(converted.collect()),
                ..req.clone()
            },
        })
    }

    /// Convert the search tools of `req`; `None` when it has none.
    pub fn convert_request(req: &ChatRequest) -> Option<ConvertedSearch> {
        let tools = req.tools.as_deref()?;
        let searches: Vec<&Map<String, Value>> = tools.iter().filter_map(claude_search).collect();
        if searches.is_empty() {
            return None;
        }
        let mut limits = searches.iter().filter_map(|tool| tool.get("max_uses"));
        let max_uses = limits.find(|limit| !limit.is_null());
        let choice = searches
            .iter()
            .any(|search| forces_search(req.tool_choice.as_ref(), search, tools))
            .then(|| json!({"type": "web_search"}));
        let converted = tools
            .iter()
            .map(|td| claude_search(td).map_or_else(|| td.clone(), openai_search))
            .collect();
        Some(ConvertedSearch {
            choice,
            max_uses: max_uses.cloned(),
            is_only_builtin: tools
                .iter()
                .filter(|td| matches!(td, ToolDef::Other(_)))
                .count()
                == 1,
            lost_member: searches
                .iter()
                .flat_map(|tool| tool.keys())
                .any(|key| !MATCHED_TOOL_MEMBERS.contains(&key.as_str())),
            request: ChatRequest {
                tools: Some(converted),
                ..req.clone()
            },
        })
    }

    fn claude_search(td: &ToolDef) -> Option<&Map<String, Value>> {
        let ToolDef::Other(Value::Object(tool)) = td else {
            return None;
        };
        is_claude_search_type(tool.get("type")?.as_str()?).then_some(tool)
    }

    /// OpenAI's search tool with the settings `tool` shares with it. An empty
    /// domain list restricts nothing and is left out.
    fn openai_search(tool: &Map<String, Value>) -> ToolDef {
        let states = |value: &&Value| !value.is_null() && **value != json!([]);
        let mut search = Map::from_iter([("type".to_owned(), json!("web_search"))]);
        let filters: Map<String, Value> = ["allowed_domains", "blocked_domains"]
            .into_iter()
            .filter_map(|key| Some((key.to_owned(), tool.get(key).filter(states)?.clone())))
            .collect();
        if !filters.is_empty() {
            search.insert("filters".into(), Value::Object(filters));
        }
        if let Some(location) = tool.get("user_location").filter(states) {
            search.insert("user_location".into(), location.clone());
        }
        ToolDef::Other(Value::Object(search))
    }

    /// Whether `choice` names the search tool `search`, and no client function
    /// has the same name: the name then means the function.
    fn forces_search(
        choice: Option<&Value>,
        search: &Map<String, Value>,
        tools: &[ToolDef],
    ) -> bool {
        let Some(choice) = choice.filter(|choice| choice.get("type") == Some(&json!("tool")))
        else {
            return false;
        };
        let named = choice.get("name").and_then(Value::as_str);
        named.is_some()
            && named == search.get("name").and_then(Value::as_str)
            && !tools
                .iter()
                .any(|td| matches!(td, ToolDef::Custom(f) if Some(f.name.as_str()) == named))
    }

    /// Where one text part of a reply stands in the one text a Chat client gets.
    #[derive(Debug)]
    struct Place {
        start: usize,
        end: usize,
        is_in_one_piece: bool,
        /// Of the text the client was sent, to compare the finished part with.
        digest: Sha256,
    }

    impl Place {
        /// Whether the client was sent `text` here, in one piece.
        fn is_of(&self, text: &str) -> bool {
            self.is_in_one_piece && self.digest.clone().finalize() == Sha256::digest(text)
        }
    }

    /// The sources of a reply for a Chat client, which gets the text of every
    /// part joined: a citation counts from the start of its own part.
    #[derive(Debug, Default)]
    pub struct ChatSources {
        chars: usize,
        /// The parts the client was sent text of and whose sources it was not,
        /// by the index of their item and their own.
        places: BTreeMap<(u32, u32), Place>,
        /// How many parts had a place, at most [`MAX_FOLLOWED_PARTS`].
        followed: usize,
        /// How often each cited text, by its digest, had its sources taken from a
        /// finished item: a stream lists all items again in its last event. Not
        /// by index, which two items can share.
        taken: HashMap<[u8; 32], usize>,
        /// The bytes of all sources so far.
        bytes: usize,
        is_lost: bool,
    }

    impl ChatSources {
        /// The sources of a whole reply, whose items are `output`, and whether
        /// a citation was left out.
        pub fn of_output(output: &[Value]) -> (Vec<Value>, bool) {
            let mut reply = Self::default();
            let mut sources = Vec::new();
            for (index, item) in (0..).zip(output) {
                for (at, part) in text_parts(item) {
                    reply.push_text(index, at, text_of(part));
                }
                sources.extend(reply.take(index, item));
            }
            (sources, reply.is_lost)
        }

        /// Note that the client was sent `text` as the next of part `at` of the
        /// item `index`.
        pub fn push_text(&mut self, index: u32, at: u32, text: &str) {
            if text.is_empty() {
                return;
            }
            let start = self.chars;
            self.chars += text.chars().count();
            let place = match self.places.entry((index, at)) {
                Entry::Occupied(place) => place.into_mut(),
                Entry::Vacant(_) if self.followed >= MAX_FOLLOWED_PARTS => return,
                Entry::Vacant(place) => {
                    self.followed += 1;
                    place.insert(Place {
                        start,
                        end: start,
                        is_in_one_piece: true,
                        digest: Sha256::new(),
                    })
                }
            };
            place.is_in_one_piece &= place.end == start;
            place.end = self.chars;
            place.digest.update(text);
        }

        /// The sources the finished `item` at `index` names.
        pub fn take(&mut self, index: u32, item: &Value) -> Vec<Value> {
            self.take_parts(index, item, false)
        }

        /// The sources of `item`, number `index` in the last event of a stream,
        /// that [`Self::take`] was not given before.
        pub fn take_rest(&mut self, index: u32, item: &Value) -> Vec<Value> {
            self.take_parts(index, item, true)
        }

        fn take_parts(&mut self, index: u32, item: &Value, is_last_event: bool) -> Vec<Value> {
            let mut sources = Vec::new();
            for (at, part) in text_parts(item) {
                let place = self.places.remove(&(index, at));
                let cited = part.get("annotations").and_then(Value::as_array);
                let Some(cited) = cited.filter(|cited| !cited.is_empty()) else {
                    continue;
                };
                let text = text_of(part);
                let place = place.filter(|place| place.is_of(text));
                let cited_text = Sha256::digest(json!([text, cited]).to_string()).into();
                let Some(place) = place else {
                    let earlier = self.taken.get_mut(&cited_text);
                    match earlier.filter(|times| is_last_event && **times > 0) {
                        Some(times) => *times -= 1,
                        None => self.is_lost = true,
                    }
                    continue;
                };
                if !is_last_event {
                    *self.taken.entry(cited_text).or_default() += 1;
                }
                let mut held = 0;
                for citation in cited {
                    let source = placed(citation, &place);
                    let source = source.filter(|source| self.holds(&mut held, source));
                    self.is_lost |= source.is_none();
                    sources.extend(source);
                }
            }
            sources
        }

        /// Take `source` into the part that holds `held` bytes, unless that
        /// passes a limit.
        fn holds(&mut self, held: &mut usize, source: &Value) -> bool {
            let bytes = source.to_string().len();
            let fits =
                *held + bytes <= MAX_BYTES_PER_SEARCH && self.bytes + bytes <= MAX_BYTES_PER_REPLY;
            if fits {
                *held += bytes;
                self.bytes += bytes;
            }
            fits
        }

        /// Whether a citation was left out: one of another kind, one that names
        /// no text the client has, or one past a limit.
        pub const fn is_lost(&self) -> bool {
            self.is_lost
        }
    }

    fn text_of(part: &Value) -> &str {
        part.get("text").and_then(Value::as_str).unwrap_or_default()
    }

    /// The citation of a page `citation` in the Chat form, moved from its part
    /// to `place`. An end past the part's text stands for the text's end.
    fn placed(citation: &Value, place: &Place) -> Option<Value> {
        let index = |key: &str| usize::try_from(citation.get(key)?.as_u64()?).ok();
        let text = |key: &str| citation.get(key).and_then(Value::as_str);
        let url = text("url").filter(|_| is_url_citation(citation))?;
        let title = text("title").filter(|title| !title.is_empty());
        let start = place.start.checked_add(index("start_index")?)?;
        let end = place
            .start
            .saturating_add(index("end_index")?)
            .min(place.end);
        (start < end).then(|| chat_source(url, title.unwrap_or(url), start, end))
    }

    /// The text parts of the message `item`, each with its index.
    fn text_parts(item: &Value) -> impl Iterator<Item = (u32, &Value)> {
        let is_message = item.get("type").is_some_and(|kind| kind == "message");
        let parts = item.get("content").filter(|_| is_message);
        let parts = parts.and_then(Value::as_array).into_iter().flatten();
        (0..)
            .zip(parts)
            .filter(|(_, part)| part.get("type").is_some_and(|kind| kind == "output_text"))
    }

    /// Whether the output item `item` is one search to count: a completed one
    /// that searched, or that does not say what it did. `is_final` is whether
    /// the upstream sent it as a finished item.
    pub fn counts_as_search(item: &Value, is_final: bool) -> bool {
        SearchCall::read(item, is_final).is_some_and(|call| call.completed)
    }

    /// A `web_search_call` item that searched, as against one that opened a
    /// page or searched within one.
    struct SearchCall<'a> {
        id: &'a str,
        completed: bool,
        query: &'a str,
        sources: Option<&'a Vec<Value>>,
    }

    impl<'a> SearchCall<'a> {
        fn read(item: &'a Value, is_final: bool) -> Option<Self> {
            let text = |value: Option<&'a Value>| value.and_then(Value::as_str);
            if text(item.get("type")) != Some("web_search_call") {
                return None;
            }
            let action = item.get("action").filter(|action| !action.is_null());
            if action.is_some_and(|action| text(action.get("type")) != Some("search")) {
                return None;
            }
            let member = |key: &str| action.and_then(|action| action.get(key));
            let listed = member("queries").and_then(|queries| queries.get(0));
            let query = text(member("query")).filter(|query| !query.is_empty());
            Some(Self {
                id: text(item.get("id")).unwrap_or_default(),
                completed: text(item.get("status")).map_or(is_final, |s| s == "completed"),
                query: query.or_else(|| text(listed)).unwrap_or_default(),
                sources: member("sources").and_then(Value::as_array),
            })
        }
    }

    /// A cited title and its size written out, taken once: any number of
    /// sources can share it.
    #[derive(Debug)]
    struct Title {
        text: String,
        written: usize,
    }

    /// What one reply's searches were converted to so far.
    #[derive(Debug, Default)]
    pub struct ConvertedReply {
        /// The title a citation gives each address; empty for a stream, whose
        /// citations arrive after the search.
        titles: HashMap<String, Title>,
        searches: usize,
        bytes: usize,
        cut: bool,
    }

    impl ConvertedReply {
        /// For a whole reply, whose `output` holds the citations already.
        pub fn of_output(output: &[Value]) -> Self {
            Self {
                titles: cited_titles(output.iter().flat_map(annotations)),
                ..Self::default()
            }
        }

        /// Whether a query or a source was left out for its size since the
        /// last call.
        pub const fn take_cut(&mut self) -> bool {
            std::mem::replace(&mut self.cut, false)
        }

        /// The `server_tool_use` and `web_search_tool_result` blocks of the
        /// search `item`; `None` when it is no search. One that failed, never
        /// finished or lists no sources becomes an error result, as does one
        /// none of whose sources can be shown: only an empty list means that
        /// nothing was found.
        pub fn convert(&mut self, item: &Value, is_final: bool) -> Option<[Value; 2]> {
            let call = SearchCall::read(item, is_final)?;
            self.searches += 1;
            let id = own_id(self.searches, call.id);
            let mut held = 0;
            let query = if self.holds(&mut held, written(call.query)) {
                call.query
            } else {
                ""
            };
            let sources = call.sources.filter(|_| call.completed);
            let results = sources.map(|sources| self.results(sources, &mut held));
            let content = match (results, sources) {
                (Some(results), Some(sources)) if sources.is_empty() || !results.is_empty() => {
                    Value::Array(results)
                }
                _ => json!({"type": "web_search_tool_result_error", "error_code": "unavailable"}),
            };
            Some([
                json!({"type": "server_tool_use", "id": id, "name": "web_search",
                       "input": {"query": query}}),
                json!({"type": "web_search_tool_result", "tool_use_id": id, "content": content}),
            ])
        }

        /// The results for `sources`, read until a loss is noted and not even
        /// the smallest result has room.
        fn results(&mut self, sources: &[Value], held: &mut usize) -> Vec<Value> {
            let mut shown = Vec::new();
            for source in sources {
                if self.cut && !self.has_room(*held, RESULT_FRAME.len()) {
                    break;
                }
                shown.extend(self.result(source, held));
            }
            shown
        }

        /// The result for one source, when it names a page and there is room.
        /// Built only then, so a title is copied no more often than it is sent.
        fn result(&mut self, source: &Value, held: &mut usize) -> Option<Value> {
            let url = source.get("url")?.as_str()?;
            let url_written = written(url);
            let title_written = self.titles.get(url).map_or(url_written, |t| t.written);
            if !self.holds(held, RESULT_FRAME.len() + url_written + title_written) {
                return None;
            }
            let title = self.titles.get(url).map_or(url, |title| &title.text);
            Some(json!({"type": "web_search_result", "url": url, "title": title}))
        }

        const fn has_room(&self, held: usize, bytes: usize) -> bool {
            held.saturating_add(bytes) <= MAX_BYTES_PER_SEARCH
                && self.bytes.saturating_add(bytes) <= MAX_BYTES_PER_REPLY
        }

        /// Take `bytes` more into the search that holds `held`, unless that
        /// passes a limit.
        const fn holds(&mut self, held: &mut usize, bytes: usize) -> bool {
            let fits = self.has_room(*held, bytes);
            if fits {
                *held += bytes;
                self.bytes += bytes;
            } else {
                self.cut = true;
            }
            fits
        }
    }

    /// The size of `text` as a JSON string.
    fn written(text: &str) -> usize {
        json!(text).to_string().len()
    }

    /// The id of both blocks of a reply's search number `place`: unique in the
    /// reply by its place, and across replies by the item's own id.
    fn own_id(place: usize, item_id: &str) -> String {
        let plain = |c: char| if c.is_ascii_alphanumeric() { c } else { '_' };
        let suffix: String = if item_id.is_empty() {
            uuid::Uuid::new_v4().simple().to_string()
        } else {
            item_id.chars().take(MAX_ITEM_ID_CHARS).map(plain).collect()
        };
        format!("{OWN_ID_PREFIX}{place}_{suffix}")
    }

    /// The title the first `url_citation` in `annotations` with one gives each
    /// address.
    fn cited_titles<'a>(annotations: impl Iterator<Item = &'a Value>) -> HashMap<String, Title> {
        let mut titles = HashMap::new();
        for citation in annotations.filter(|annotation| is_url_citation(annotation)) {
            let text = |key: &str| citation.get(key).and_then(Value::as_str);
            if let (Some(url), Some(title)) = (text("url"), text("title"))
                && !title.is_empty()
            {
                titles.entry(url.to_owned()).or_insert_with(|| Title {
                    text: title.to_owned(),
                    written: written(title),
                });
            }
        }
        titles
    }

    /// Whether the text of the output item `item` cites a page.
    pub fn has_url_citation(item: &Value) -> bool {
        annotations(item).any(is_url_citation)
    }

    /// The annotations of every content part of the output item `item`.
    fn annotations(item: &Value) -> impl Iterator<Item = &Value> {
        let parts = item.get("content").and_then(Value::as_array);
        parts
            .into_iter()
            .flatten()
            .filter_map(|part| part.get("annotations")?.as_array())
            .flatten()
    }

    fn is_url_citation(annotation: &Value) -> bool {
        annotation.get("type").and_then(Value::as_str) == Some("url_citation")
    }
}

/// OpenAI Responses to and from Claude's format, for a Responses client, and
/// the search a Chat client's option offers.
#[cfg(feature = "anthropic-api")]
mod claude {
    use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

    use routectl_core::tool_def::{
        RESPONSES_HOSTED_WEB_SEARCH_TYPES, chat_search_option, freeform_tool_name,
        is_hosted_search_type, offered_chat_search,
    };
    use routectl_core::{ChatRequest, ContentPart, KnownContentPart, RequestProvenance, ToolDef};
    use serde_json::{Map, Value, json};

    use super::{chat_source, responses_tool};
    use crate::anthropic_api::request::carries_tool;
    use crate::anthropic_api::sse_opaque::{
        MAX_OPAQUE_BYTES_PER_BLOCK, MAX_TOTAL_OPAQUE_BYTES_PER_STREAM,
    };

    /// Claude's search tool: the version that searches directly, and the name
    /// it must have.
    const TOOL_TYPE: &str = "web_search_20250305";
    const TOOL_NAME: &str = "web_search";

    const CALL_BLOCK: &str = "server_tool_use";
    const RESULT_BLOCK: &str = "web_search_tool_result";
    const ITEM_TYPE: &str = "web_search_call";
    const COMPLETED: &str = "completed";
    const CITATION: &str = "web_search_result_location";

    /// How the id of every search item made here starts.
    const OWN_ITEM_ID_PREFIX: &str = "ws_routectl_";

    /// Most characters of an own item id: OpenAI takes no longer one back.
    const MAX_ITEM_ID_CHARS: usize = 64;

    /// Most kinds of loss named for one reply.
    const MAX_LOSSES_NAMED: usize = 16;

    /// The converted citations of the text among `parts`, taken off it.
    pub fn take_citations(parts: &mut [ContentPart]) -> Vec<Value> {
        let mut taken = Vec::new();
        for part in parts {
            if let ContentPart::Known(KnownContentPart::Text { citations, .. }) = part
                && let Some(Value::Array(cited)) = citations.take()
            {
                taken.extend(cited);
            }
        }
        taken
    }

    /// Whether the body for `req` on Claude's own API carries the client's
    /// hosted search in Claude's form. Claude tells tools apart by name, so it
    /// does not when another tool it is sent has the name.
    pub fn sends_claude_search(req: &ChatRequest) -> bool {
        let tools = req.tools.as_deref().unwrap_or_default();
        let offers_one = match req.routectl_internal.provenance {
            RequestProvenance::ResponsesIngress => {
                tools.iter().any(|td| responses_search(td).is_some())
            }
            _ => offered_chat_search(req).is_some(),
        };
        offers_one
            && req.tool_choice.as_ref().is_none_or(|c| c != "none")
            && !tools.iter().any(holds_the_name)
    }

    /// `req` with its hosted search and a choice that forces it in Claude's
    /// form, and whether a setting was left out; `None` when it sends none.
    pub fn convert_for_claude(req: &ChatRequest) -> Option<(ChatRequest, bool)> {
        if !sends_claude_search(req) {
            return None;
        }
        let tools = req.tools.as_deref()?;
        let choice = req.tool_choice.as_ref();
        let is_forced =
            choice.is_some_and(|c| names_search(c, tools) || list_leaves_only_search(c, tools));
        let mut lost_setting = false;
        let mut is_first = true;
        let converted = tools
            .iter()
            .filter_map(|td| {
                let Some(search) = responses_search(td) else {
                    return Some(td.clone());
                };
                if !std::mem::take(&mut is_first) {
                    lost_setting = true;
                    return None;
                }
                let option = chat_search_option(req, td).map(responses_tool);
                let (tool, is_cut) = claude_tool(option.as_ref().map_or(search, |(own, _)| own));
                lost_setting |= is_cut || option.is_some_and(|(_, is_cut)| is_cut);
                Some(ToolDef::Other(tool))
            })
            .collect();
        let forced = json!({"type": "tool", "name": TOOL_NAME});
        let request = ChatRequest {
            tools: Some(converted),
            tool_choice: if is_forced {
                Some(forced)
            } else {
                choice.cloned()
            },
            ..req.clone()
        };
        Some((request, lost_setting))
    }

    fn responses_search(td: &ToolDef) -> Option<&Map<String, Value>> {
        let ToolDef::Other(Value::Object(tool)) = td else {
            return None;
        };
        let tool_type = tool.get("type")?.as_str()?;
        RESPONSES_HOSTED_WEB_SEARCH_TYPES
            .contains(&tool_type)
            .then_some(tool)
    }

    fn holds_the_name(td: &ToolDef) -> bool {
        let name = match td {
            ToolDef::Custom(c) => Some(c.name.as_str()),
            ToolDef::Other(v) => v.get("name").and_then(Value::as_str),
        };
        name == Some(TOOL_NAME) && responses_search(td).is_none() && carries_tool(td, None)
    }

    /// Claude's search tool with the settings `search` shares with it, and
    /// whether another was left out. An empty domain list restricts nothing.
    /// Claude has no cached-only search, so `external_web_access` says nothing.
    fn claude_tool(search: &Map<String, Value>) -> (Value, bool) {
        let mut tool = Map::from_iter([
            ("type".to_owned(), json!(TOOL_TYPE)),
            ("name".to_owned(), json!(TOOL_NAME)),
        ]);
        let mut is_lost = false;
        for (key, value) in search.iter().filter(|(_, value)| !value.is_null()) {
            match (key.as_str(), value) {
                ("type" | "name" | "external_web_access", _) => {}
                ("cache_control", _) => {
                    tool.insert(key.clone(), value.clone());
                }
                ("user_location", Value::Object(location)) => {
                    let mut location = location.clone();
                    // Optional for OpenAI and required by Claude; both have
                    // this one value.
                    location
                        .entry("type")
                        .or_insert_with(|| json!("approximate"));
                    tool.insert(key.clone(), Value::Object(location));
                }
                ("filters", Value::Object(filters)) => {
                    for (key, list) in filters.iter().filter(|(_, list)| !list.is_null()) {
                        if !matches!(key.as_str(), "allowed_domains" | "blocked_domains") {
                            is_lost = true;
                        } else if *list != json!([]) {
                            tool.insert(key.clone(), list.clone());
                        }
                    }
                }
                _ => is_lost = true,
            }
        }
        (Value::Object(tool), is_lost)
    }

    fn type_of(value: &Value) -> Option<&str> {
        value.get("type").and_then(Value::as_str)
    }

    /// The tool name a choice, or an entry of an allowed-tools list, carries.
    fn name_in(choice: &Value) -> Option<&str> {
        let at = ["", "/name", "/function/name", "/custom/name", "/tool/name"];
        at.iter()
            .find_map(|at| choice.pointer(at).and_then(Value::as_str))
    }

    /// The name of a tool the client runs itself.
    fn client_tool_name(td: &ToolDef) -> Option<&str> {
        match td {
            ToolDef::Custom(c) => Some(&c.name),
            ToolDef::Other(v) => freeform_tool_name(v),
        }
    }

    /// Whether `choice`, or an entry of an allowed-tools list, names the
    /// hosted search, by type or by a name no tool of the client's own has.
    /// The router reads a choice that requires a search the same way.
    fn names_search(choice: &Value, tools: &[ToolDef]) -> bool {
        let is_own_name = |td: &ToolDef, name: &str| {
            responses_search(td)
                .and_then(|search| search.get("name"))
                .is_some_and(|own| own == name)
        };
        type_of(choice).is_some_and(is_hosted_search_type)
            || name_in(choice).is_some_and(|name| {
                !tools.iter().any(|td| client_tool_name(td) == Some(name))
                    && (is_hosted_search_type(name) || tools.iter().any(|td| is_own_name(td, name)))
            })
    }

    /// Whether `choice` is an allowed-tools list that requires a call and
    /// leaves the model only the search to call.
    fn list_leaves_only_search(choice: &Value, tools: &[ToolDef]) -> bool {
        if type_of(choice) != Some("allowed_tools") {
            return false;
        }
        let list = choice.get("allowed_tools").unwrap_or(choice);
        let entries = list.get("tools").and_then(Value::as_array);
        let Some(entries) = entries.filter(|_| list.get("mode") == Some(&json!("required"))) else {
            return false;
        };
        let is_allowed = |td: &ToolDef| {
            entries.iter().any(|entry| match (td, name_in(entry)) {
                (ToolDef::Custom(c), name) => {
                    name == Some(c.name.as_str())
                        && !type_of(entry).is_some_and(is_hosted_search_type)
                }
                (ToolDef::Other(v), Some(name)) => v.get("name").is_some_and(|own| own == name),
                (ToolDef::Other(v), None) => type_of(v).is_some() && type_of(v) == type_of(entry),
            })
        };
        entries.iter().any(|entry| names_search(entry, tools))
            && !tools.iter().any(|td| {
                responses_search(td).is_none() && carries_tool(td, None) && is_allowed(td)
            })
    }

    /// Whether the search behind an output item of type `kind` with the members
    /// `item` ran; `None` for any item not made here from a Claude reply. An
    /// upstream can give an item of another type any id.
    pub fn converted_search_ran(kind: &str, item: &Map<String, Value>) -> Option<bool> {
        let id = item.get("id")?.as_str()?;
        (kind == ITEM_TYPE && id.starts_with(OWN_ITEM_ID_PREFIX))
            .then(|| item.get("status").is_some_and(|status| status == COMPLETED))
    }

    /// A search whose result has not come.
    #[derive(Debug)]
    struct Call {
        id: String,
        query: String,
    }

    /// The searches whose results have not come, in the order they were called.
    #[derive(Debug, Default)]
    struct Waiting {
        calls: BTreeMap<usize, Call>,
        /// The numbers of the calls with each id, oldest first.
        by_id: HashMap<String, VecDeque<usize>>,
        called: usize,
    }

    impl Waiting {
        fn add(&mut self, call: Call) {
            self.called += 1;
            let numbers = self.by_id.entry(call.id.clone()).or_default();
            numbers.push_back(self.called);
            self.calls.insert(self.called, call);
        }

        /// The oldest call with `id`: the one a result with that id answers.
        fn answered(&mut self, id: &str) -> Option<Call> {
            let number = self.by_id.get_mut(id)?.pop_front()?;
            self.calls.remove(&number)
        }

        /// The newest call.
        fn newest(&mut self) -> Option<Call> {
            let (_, call) = self.calls.pop_last()?;
            self.by_id.get_mut(&call.id)?.pop_back();
            Some(call)
        }

        fn all(&mut self) -> impl Iterator<Item = Call> + use<> {
            self.by_id.clear();
            std::mem::take(&mut self.calls).into_values()
        }
    }

    /// The search block a stream has open.
    #[derive(Debug)]
    enum OpenBlock {
        Call {
            id: String,
            start_input: Value,
            input: String,
        },
        /// Its item, made as it opened: the whole result comes with that event.
        Result(Option<Value>),
    }

    /// The text block being read: its length in characters, and the address and
    /// title of each page it cites.
    #[derive(Debug, Default)]
    struct CitedText {
        /// The characters of the reply's text before the block.
        start: usize,
        chars: usize,
        held: usize,
        pages: Vec<(String, String)>,
        addresses: HashSet<String>,
    }

    /// The searches of one Claude reply, each made one `web_search_call` item
    /// from its two blocks, and the pages its text cites. Holds a query,
    /// addresses and titles, never a result's or a citation's other content.
    #[derive(Debug, Default)]
    pub struct ClaudeSearches {
        waiting: Waiting,
        open: Option<OpenBlock>,
        made: usize,
        bytes: usize,
        holds_search: bool,
        unsent: Vec<String>,
        text: CitedText,
        /// The characters of all text so far.
        chars: usize,
        lost_citation: bool,
        lost_thinking: bool,
        is_for_chat: bool,
    }

    impl ClaudeSearches {
        /// For a Chat client, whose reply is one text: its citations take the
        /// Chat form and count from the start of that text.
        pub fn for_chat() -> Self {
            Self {
                is_for_chat: true,
                ..Self::default()
            }
        }

        pub const fn is_for_chat(&self) -> bool {
            self.is_for_chat
        }

        /// Whether thinking that starts now goes to the client as text alone.
        /// A Chat client's next request holds no search, and by Anthropic's
        /// documentation Claude checks signed thinking against what stood
        /// before it, so none from after a search may come back signed.
        pub const fn unsigns_thinking(&self) -> bool {
            self.is_for_chat && self.holds_search
        }

        /// Note a thinking block with no text to send in its place.
        pub const fn lose_thinking(&mut self) {
            self.lost_thinking = true;
        }

        /// Whether the reply held thinking the client was not sent.
        pub const fn lost_thinking(&self) -> bool {
            self.lost_thinking
        }

        /// Take the thinking that goes to the client as text alone off the
        /// whole reply `body`; its text.
        pub fn take_unsigned_thinking(&mut self, body: &mut Value) -> String {
            let mut taken = String::new();
            let blocks = body.get_mut("content").and_then(Value::as_array_mut);
            let Some(blocks) = blocks.filter(|_| self.is_for_chat) else {
                return taken;
            };
            let mut has_searched = false;
            blocks.retain(|block| {
                let kind = type_of(block).unwrap_or_default();
                has_searched |= block.as_object().is_some_and(|b| is_search(kind, b));
                if !has_searched || !matches!(kind, "thinking" | "redacted_thinking") {
                    return true;
                }
                let member = |key: &str| block.get(key).and_then(Value::as_str);
                let text = member("thinking").unwrap_or_default();
                let is_blank = kind == "thinking" && member("signature").is_none();
                self.lost_thinking |= text.is_empty() && !is_blank;
                taken.push_str(text);
                false
            });
            taken
        }

        /// Put the citations of the text among `parts` in the client's form.
        /// Replace the search blocks by their items, each where its result
        /// stands, or its call when none came, and drop every other block the
        /// canonical form does not model; a reply with no search block keeps
        /// its blocks. In a reply that searched or cites a page, `thinking`,
        /// from [`thinking_places`], goes back in its place among them, and the
        /// result is `true`.
        pub fn convert_parts(
            &mut self,
            parts: &mut Vec<ContentPart>,
            thinking: Vec<(usize, ContentPart)>,
        ) -> bool {
            let mut blocks = parts.iter().filter_map(as_block);
            let has_search = blocks.any(|(kind, block)| is_search(kind, block));
            let merged = in_place(std::mem::take(parts), thinking);
            let mut cites_page = false;
            let unanswered = calls_without_result(&merged);
            let mut kept = Vec::with_capacity(merged.len());
            for (at, mut part) in merged.into_iter().enumerate() {
                if let ContentPart::Known(KnownContentPart::Text {
                    text, citations, ..
                }) = &mut part
                {
                    self.open_text(citations.as_ref());
                    self.push_text(text);
                    let cited = self.close_text();
                    cites_page |= !cited.is_empty();
                    *citations = (!cited.is_empty()).then_some(Value::Array(cited));
                }
                let Some((kind, block)) = as_block(&part).filter(|_| has_search) else {
                    kept.push(part);
                    continue;
                };
                if !is_search(kind, block) {
                    self.leave_out(kind);
                } else if kind == RESULT_BLOCK {
                    kept.extend(self.answer(block).map(item_part));
                } else {
                    let input = block.get("input").unwrap_or(&Value::Null);
                    let is_kept = self.call(text(block, "id"), input);
                    if is_kept && unanswered.contains(&at) {
                        let call = self.waiting.newest();
                        kept.extend(call.map(|call| item_part(self.incomplete(&call))));
                    }
                }
            }
            kept.extend(self.unanswered().into_iter().map(item_part));
            let is_converted = has_search || cites_page;
            if !is_converted {
                kept.retain(|part| !is_thinking(part));
            }
            *parts = kept;
            is_converted
        }

        /// Take in the opening of a streamed block the canonical form does not
        /// model; `false` when it is no search block.
        pub fn open_block(&mut self, block: &Value) -> bool {
            let (kind, Some(block)) = (type_of(block).unwrap_or("unknown"), block.as_object())
            else {
                return false;
            };
            if !is_search(kind, block) {
                self.leave_out(kind);
                return false;
            }
            self.open = Some(if kind == RESULT_BLOCK {
                OpenBlock::Result(self.answer(block))
            } else {
                OpenBlock::Call {
                    id: text(block, "id").to_owned(),
                    start_input: block.get("input").cloned().unwrap_or_default(),
                    input: String::new(),
                }
            });
            true
        }

        /// Whether the open block is one [`Self::open_block`] took.
        pub const fn is_open(&self) -> bool {
            self.open.is_some()
        }

        /// Add streamed input to the open call. One past the limit stays cut,
        /// so it does not parse and the query reads as unknown.
        pub fn push_input(&mut self, part: &str) {
            if let Some(OpenBlock::Call { input, .. }) = &mut self.open {
                let room = (MAX_OPAQUE_BYTES_PER_BLOCK + 1).saturating_sub(input.len());
                input.push_str(&part[..part.floor_char_boundary(room)]);
            }
        }

        /// Close the open block; the item of a search whose result this was.
        pub fn close_block(&mut self) -> Option<Value> {
            match self.open.take()? {
                OpenBlock::Result(item) => item,
                OpenBlock::Call {
                    id,
                    start_input,
                    input,
                } => {
                    let streamed = serde_json::from_str(&input).unwrap_or_default();
                    let whole = if input.is_empty() {
                        start_input
                    } else {
                        streamed
                    };
                    self.call(&id, &whole);
                    None
                }
            }
        }

        /// Start a text block, with the citations it opens with.
        pub fn open_text(&mut self, citations: Option<&Value>) {
            self.text = CitedText {
                start: self.chars,
                ..CitedText::default()
            };
            for citation in citations.and_then(Value::as_array).into_iter().flatten() {
                self.cite(citation);
            }
        }

        /// Add `part` to the length of the open text block.
        pub fn push_text(&mut self, part: &str) {
            let chars = part.chars().count();
            self.text.chars += chars;
            self.chars += chars;
        }

        /// Take in a citation of the open text block. A page counts once per
        /// block, because each citation covers the whole block. One that names
        /// no page a search found, or does not fit the limits, is lost.
        pub fn cite(&mut self, citation: &Value) {
            let member = |key: &str| citation.get(key).and_then(Value::as_str);
            let is_page = type_of(citation) == Some(CITATION);
            let Some(url) = member("url").filter(|_| is_page) else {
                self.lost_citation = true;
                return;
            };
            if self.text.addresses.contains(url) {
                return;
            }
            let title = member("title").filter(|t| !t.is_empty()).unwrap_or(url);
            let bytes = url_citation(url, title, 0).to_string().len();
            let mut held = self.text.held;
            if self.holds(&mut held, bytes) {
                self.text.held = held;
                self.text.addresses.insert(url.to_owned());
                self.text.pages.push((url.to_owned(), title.to_owned()));
            } else {
                self.lost_citation = true;
            }
        }

        /// Close the open text block; its citations, each spanning the whole
        /// block, counted from its start or, for a Chat client, the reply's.
        pub fn close_text(&mut self) -> Vec<Value> {
            let text = std::mem::take(&mut self.text);
            if text.chars == 0 {
                self.lost_citation |= !text.pages.is_empty();
                return Vec::new();
            }
            let pages = text.pages.iter();
            if self.is_for_chat {
                let (start, end) = (text.start, text.start + text.chars);
                return pages
                    .map(|(url, title)| chat_source(url, title, start, end))
                    .collect();
            }
            pages
                .map(|(url, title)| url_citation(url, title, text.chars))
                .collect()
        }

        /// Note a citation that stands on no open text block.
        pub const fn lose_citation(&mut self) {
            self.lost_citation = true;
        }

        /// Whether the reply held a citation the client was not sent.
        pub const fn lost_citation(&self) -> bool {
            self.lost_citation
        }

        /// The items of the searches no result came for.
        pub fn unanswered(&mut self) -> Vec<Value> {
            let calls = self.waiting.all();
            calls.map(|call| self.incomplete(&call)).collect()
        }

        fn incomplete(&mut self, call: &Call) -> Value {
            self.item(call, "incomplete", None)
        }

        /// The types of what a reply that searched held and the client was not
        /// sent; empty for a reply that did not search.
        pub fn take_unsent(&mut self) -> Vec<String> {
            if self.holds_search {
                std::mem::take(&mut self.unsent)
            } else {
                Vec::new()
            }
        }

        /// Wait for the result of a search; `false` when it is past the limits.
        fn call(&mut self, id: &str, input: &Value) -> bool {
            self.holds_search = true;
            let mut held = 0;
            if !self.holds(&mut held, id.len().saturating_add(size_of::<Call>())) {
                self.leave_out(CALL_BLOCK);
                return false;
            }
            let query = input.get("query").and_then(Value::as_str);
            let query = query.unwrap_or_default();
            let fits = self.holds(&mut held, query.len());
            if !fits {
                self.leave_out("search query past the size limit");
            }
            self.waiting.add(Call {
                id: id.to_owned(),
                query: if fits {
                    query.to_owned()
                } else {
                    String::new()
                },
            });
            true
        }

        /// The item of the search that `result` answers. The addresses that
        /// fit are its sources; a list none of whose pages can be named has
        /// none, because only an empty one means that nothing was found.
        fn answer(&mut self, result: &Map<String, Value>) -> Option<Value> {
            self.holds_search = true;
            let id = text(result, "tool_use_id");
            let Some(call) = self.waiting.answered(id) else {
                self.leave_out(RESULT_BLOCK);
                return None;
            };
            let Some(pages) = result.get("content").and_then(Value::as_array) else {
                return Some(self.item(&call, "failed", None));
            };
            let mut held = 0;
            let mut sources = Vec::new();
            for url in pages.iter().filter_map(|page| page.get("url")?.as_str()) {
                let source = json!({"type": "url", "url": url});
                if self.holds(&mut held, source.to_string().len()) {
                    sources.push(source);
                } else {
                    self.leave_out("search result addresses past the size limit");
                }
            }
            let sources = (pages.is_empty() || !sources.is_empty()).then_some(sources);
            Some(self.item(&call, COMPLETED, sources))
        }

        fn item(&mut self, call: &Call, status: &str, sources: Option<Vec<Value>>) -> Value {
            self.made += 1;
            let query = Some(call.query.as_str()).filter(|query| !query.is_empty());
            let queries: Vec<&str> = query.into_iter().collect();
            let mut action = json!({"type": "search", "query": call.query, "queries": queries});
            if let Some(sources) = sources {
                action["sources"] = Value::Array(sources);
            }
            json!({"type": ITEM_TYPE, "id": own_item_id(self.made, &call.id),
                   "status": status, "action": action})
        }

        fn leave_out(&mut self, kind: &str) {
            if self.unsent.len() < MAX_LOSSES_NAMED && !self.unsent.iter().any(|k| k == kind) {
                self.unsent.push(kind.to_owned());
            }
        }

        /// Take `bytes` more into the block that holds `held`, unless that
        /// passes the limits on a block the parser does not model.
        const fn holds(&mut self, held: &mut usize, bytes: usize) -> bool {
            let fits = held.saturating_add(bytes) <= MAX_OPAQUE_BYTES_PER_BLOCK
                && self.bytes.saturating_add(bytes) <= MAX_TOTAL_OPAQUE_BYTES_PER_STREAM;
            if fits {
                *held += bytes;
                self.bytes += bytes;
            }
            fits
        }
    }

    /// `parts` with each of `thinking`, in order, before the part it names.
    fn in_place(parts: Vec<ContentPart>, thinking: Vec<(usize, ContentPart)>) -> Vec<ContentPart> {
        let mut merged = Vec::with_capacity(parts.len() + thinking.len());
        let mut thinking = thinking.into_iter().peekable();
        for (at, part) in parts.into_iter().enumerate() {
            while let Some((_, thought)) = thinking.next_if(|(place, _)| *place <= at) {
                merged.push(thought);
            }
            merged.push(part);
        }
        merged.extend(thinking.map(|(_, thought)| thought));
        merged
    }

    /// Where the searches among `parts` stand that no later result answers.
    /// Calls with one id take its results in turn.
    fn calls_without_result(parts: &[ContentPart]) -> HashSet<usize> {
        let mut open: HashMap<&str, VecDeque<usize>> = HashMap::new();
        for (at, part) in parts.iter().enumerate() {
            let Some((kind, block)) = as_block(part).filter(|(kind, b)| is_search(kind, b)) else {
                continue;
            };
            if kind == CALL_BLOCK {
                open.entry(text(block, "id")).or_default().push_back(at);
            } else if let Some(calls) = open.get_mut(text(block, "tool_use_id")) {
                calls.pop_front();
            }
        }
        open.into_values().flatten().collect()
    }

    const fn is_thinking(part: &ContentPart) -> bool {
        matches!(
            part,
            ContentPart::Known(
                KnownContentPart::Thinking { .. } | KnownContentPart::RedactedThinking { .. }
            )
        )
    }

    /// The thinking blocks of `body`, a whole Claude reply, each with how many
    /// canonical parts come before it. The canonical parts hold no thinking.
    pub fn thinking_places(body: &Value) -> Vec<(usize, ContentPart)> {
        let mut place = 0;
        let mut found = Vec::new();
        let blocks = body.get("content").and_then(Value::as_array);
        for block in blocks.into_iter().flatten() {
            match type_of(block) {
                Some("thinking" | "redacted_thinking") => {
                    let part = serde_json::from_value(block.clone());
                    found.extend(part.ok().map(|part| (place, part)));
                }
                Some("tool_result") => {}
                _ => place += 1,
            }
        }
        found
    }

    /// OpenAI's citation of a page, over the first `chars` characters.
    fn url_citation(url: &str, title: &str, chars: usize) -> Value {
        json!({"type": "url_citation", "url": url, "title": title,
               "start_index": 0, "end_index": chars})
    }

    fn is_search(kind: &str, block: &Map<String, Value>) -> bool {
        kind == RESULT_BLOCK || (kind == CALL_BLOCK && text(block, "name") == TOOL_NAME)
    }

    fn text<'a>(members: &'a Map<String, Value>, key: &str) -> &'a str {
        members.get(key).and_then(Value::as_str).unwrap_or_default()
    }

    fn as_block(part: &ContentPart) -> Option<(&str, &Map<String, Value>)> {
        match part {
            ContentPart::Other {
                type_tag, extras, ..
            } => Some((type_tag, extras)),
            ContentPart::Known(_) => None,
        }
    }

    fn item_part(item: Value) -> ContentPart {
        let mut extras = match item {
            Value::Object(members) => members,
            _ => Map::new(),
        };
        extras.remove("type");
        ContentPart::Other {
            type_tag: ITEM_TYPE.to_owned(),
            cache_control: None,
            extras,
        }
    }

    /// The id of a reply's search number `place`: unique in the reply by its
    /// place, and across replies by Claude's id for the call.
    fn own_item_id(place: usize, call_id: &str) -> String {
        let plain = |c: char| if c.is_ascii_alphanumeric() { c } else { '_' };
        let suffix: String = if call_id.is_empty() {
            uuid::Uuid::new_v4().simple().to_string()
        } else {
            call_id.chars().map(plain).take(MAX_ITEM_ID_CHARS).collect()
        };
        let id = format!("{OWN_ITEM_ID_PREFIX}{place}_{suffix}");
        id.chars().take(MAX_ITEM_ID_CHARS).collect()
    }
}

#[cfg(all(test, feature = "anthropic-api"))]
#[path = "hosted_search_claude_tests.rs"]
mod claude_tests;

#[cfg(all(test, feature = "openai-responses", feature = "bedrock"))]
#[path = "hosted_search_tests.rs"]
mod tests;
