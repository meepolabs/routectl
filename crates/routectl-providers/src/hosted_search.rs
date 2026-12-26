//! Conversion of a provider-run web search between Claude's format and
//! OpenAI Responses: the tool, the choice that forces it, the item a reply
//! carries, and the ids of the blocks made here.
//!
//! Pure functions over the canonical request and the upstream's JSON. The
//! egress that calls them decides which client and target they apply to, and
//! counts and logs what they report as lost. A query, an address and a title
//! are upstream or client text: nothing here logs one.

#[cfg(feature = "anthropic-api")]
use routectl_core::{ChatRequest, ContentPart, MessageContent};

#[cfg(feature = "openai-responses")]
pub use responses::{
    ConvertedReply, ConvertedSearch, convert_request, counts_as_search, has_url_citation,
};

/// How the id of every Claude-format search block made here starts. Claude
/// mints `srvtoolu_` ids too, so only the rest tells the two apart.
const OWN_ID_PREFIX: &str = "srvtoolu_routectl_";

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
    use std::collections::HashMap;

    use routectl_core::tool_def::is_claude_search_type;
    use routectl_core::{ChatRequest, ToolDef};
    use serde_json::{Map, Value, json};

    use super::OWN_ID_PREFIX;

    /// Most bytes of query and results one converted search holds, and all
    /// searches of one reply together: the limits the Messages parser holds a
    /// block it does not model to.
    const MAX_BYTES_PER_SEARCH: usize = 256 * 1024;
    const MAX_BYTES_PER_REPLY: usize = 4 * 1024 * 1024;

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

    /// A Messages client's request with its search tools in OpenAI's form.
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

#[cfg(all(test, feature = "openai-responses", feature = "bedrock"))]
#[path = "hosted_search_tests.rs"]
mod tests;
