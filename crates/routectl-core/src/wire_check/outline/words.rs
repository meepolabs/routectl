//! The words of a request an outline may show. Public protocol words only;
//! any other word of a body is shown as [`OTHER`] or counted.

/// Stands for a word no list holds.
pub const OTHER: &str = "other";

/// Stands for the kind of an object that names none.
pub const UNTYPED: &str = "untyped";

/// Roles of a message, in any client format.
pub const ROLES: &[&str] = &[
    "system",
    "developer",
    "user",
    "assistant",
    "tool",
    "function",
];

/// Tool types: those the canonical tool definition and the router's feature
/// tables name, and those the refusals recorded under
/// `routectl-router/tests/fixtures` list.
const TOOL_KINDS: &[&str] = &[
    "function",
    "custom",
    "namespace",
    "mcp",
    "mcp_toolset",
    "file_search",
    "code_interpreter",
    "local_shell",
    "web_search",
    "web_search_2025_08_26",
    "web_search_preview",
    "web_search_preview_2025_03_11",
    "web_search_20250305",
    "web_search_20260209",
    "web_search_20260318",
    "web_fetch_20250910",
    "web_fetch_20260209",
    "web_fetch_20260309",
    "web_fetch_20260318",
    "bash_20250124",
    "bash_code_execution_20250825",
    "text_editor_20250124",
    "text_editor_20250429",
    "text_editor_20250728",
    "text_editor_code_execution_20250825",
    "code_execution_20250522",
    "code_execution_20250825",
    "code_execution_20260120",
    "code_execution_20260521",
    "python_with_tools_code_execution_20250825",
    "python_with_tools_code_execution_20260120",
    "python_with_tools_code_execution_20260521",
    "computer_20250124",
    "computer_toolset_20260801",
    "browser_toolset_20260801",
    "memory_20250818",
    "tool_search_tool_bm25",
    "tool_search_tool_bm25_20251119",
    "tool_search_tool_regex",
    "tool_search_tool_regex_20251119",
    "advisor_20260301",
];

/// Kinds of a content block: those the canonical content part models, those
/// the ingress and redaction code names, and those of the recorded refusals.
const BLOCK_KINDS: &[&str] = &[
    "text",
    "image",
    "image_url",
    "file",
    "document",
    "tool_use",
    "tool_result",
    "thinking",
    "redacted_thinking",
    "server_tool_use",
    "web_search_tool_result",
    "web_search_tool_result_error",
    "web_search_result",
    "web_fetch_tool_result",
    "web_fetch_result",
    "code_execution_tool_result",
    "code_execution_result",
    "encrypted_code_execution_result",
    "bash_code_execution_tool_result",
    "bash_code_execution_result",
    "text_editor_code_execution_tool_result",
    "text_editor_code_execution_str_replace_result",
    "tool_search_tool_result",
    "tool_reference",
    "tool_addition",
    "tool_removal",
    "mcp_tool_use",
    "mcp_tool_result",
    "container_upload",
    "search_result",
    "connector_text",
    "mid_conv_system",
    "input_text",
    "input_image",
    "input_file",
    "input_audio",
    "output_text",
    "refusal",
    "summary_text",
    "reasoning_text",
    "encrypted_content",
];

/// Kinds of a Responses input item, from the ingress parser, the redaction
/// code and the reviewed items of the Responses provider.
const ITEM_KINDS: &[&str] = &[
    "message",
    "reasoning",
    "item_reference",
    "additional_tools",
    "agent_message",
    "function_call",
    "function_call_output",
    "custom_tool_call",
    "custom_tool_call_output",
    "tool_search_call",
    "tool_search_output",
    "local_shell_call",
    "local_shell_call_output",
    "shell_call",
    "shell_call_output",
    "apply_patch_call",
    "apply_patch_call_output",
    "computer_call",
    "computer_call_output",
    "web_search_call",
    "file_search_call",
    "code_interpreter_call",
    "image_generation_call",
    "mcp_call",
    "mcp_list_tools",
    "mcp_approval_response",
    "compaction",
    "compaction_summary",
    "context_compaction",
];

/// Kinds of the smaller objects: settings, sources, citations, actions.
const DETAIL_KINDS: &[&str] = &[
    "enabled",
    "disabled",
    "adaptive",
    "auto",
    "any",
    "none",
    "tool",
    "allowed_tools",
    "json_schema",
    "json_object",
    "grammar",
    "ephemeral",
    "clear_tool_uses_20250919",
    "clear_thinking_20251015",
    "input_tokens",
    "thinking_turns",
    "base64",
    "url",
    "content",
    "approximate",
    "direct",
    "char_location",
    "web_search_result_location",
    "url_citation",
    "file_citation",
    "search",
    "open_page",
    "find_in_page",
    "exec",
    "reasoning.text",
    "reasoning.summary",
    "reasoning.encrypted",
];

/// Every word a `type` may show.
pub const KINDS: [&[&str]; 4] = [TOOL_KINDS, BLOCK_KINDS, ITEM_KINDS, DETAIL_KINDS];

/// Members of messages, items and blocks shown by name.
pub const CONTENT_MEMBERS: &[&str] = &[
    "cache_control",
    "ttl",
    "scope",
    "prompt_cache_breakpoint",
    "source",
    "image_url",
    "input_audio",
    "file",
    "file_id",
    "file_url",
    "file_data",
    "filename",
    "format",
    "media_type",
    "detail",
    "title",
    "context",
    "citations",
    "annotations",
    "signature",
    "is_error",
    "caller",
    "tool_calls",
    "function_call",
    "refusal",
    "reasoning",
    "reasoning_content",
    "reasoning_details",
    "phase",
    "status",
    "namespace",
    "summary",
    "encrypted_content",
    "output",
    "action",
    "tools",
    "author",
    "recipient",
];

/// Members nearly every message or block of their kind has, or that a kind
/// implies: neither shown nor counted. `name` is shown on a message.
pub const USUAL_CONTENT_MEMBERS: &[&str] = &[
    "text",
    "id",
    "name",
    "input",
    "arguments",
    "thinking",
    "data",
    "url",
    "tool_use_id",
    "tool_call_id",
    "call_id",
    "function",
    "custom",
];

/// Members of a tool declaration shown by name.
pub const TOOL_MEMBERS: &[&str] = &[
    "cache_control",
    "ttl",
    "scope",
    "strict",
    "defer_loading",
    "eager_input_streaming",
    "input_examples",
    "allowed_callers",
    "format",
    "grammar",
    "syntax",
    "definition",
    "tools",
    "max_uses",
    "allowed_domains",
    "blocked_domains",
    "user_location",
    "search_context_size",
    "search_content_types",
    "external_web_access",
    "filters",
    "display_width_px",
    "display_height_px",
    "display_number",
    "server_label",
    "server_url",
    "allowed_tools",
    "require_approval",
    "headers",
    "authorization",
    "mcp_server_name",
    "vector_store_ids",
    "container",
];

/// Members of a tool declaration the outline describes another way.
pub const USUAL_TOOL_MEMBERS: &[&str] = &[
    "name",
    "description",
    "input_schema",
    "inputSchema",
    "parameters",
];

/// Members of a top-level setting shown by name.
pub const SETTING_MEMBERS: &[&str] = &[
    "budget_tokens",
    "display",
    "effort",
    "summary",
    "generate_summary",
    "verbosity",
    "format",
    "json_schema",
    "schema",
    "strict",
    "task_budget",
    "edits",
    "trigger",
    "keep",
    "ttl",
    "scope",
    "include_usage",
    "disable_parallel_tool_use",
    "mode",
    "function",
    "custom",
    "tools",
    "allowed_tools",
    "server_label",
    "variables",
    "search_context_size",
    "user_location",
];

/// Members of a top-level setting that say nothing by being there.
pub const USUAL_SETTING_MEMBERS: &[&str] = &["name"];

/// The constant of `list` equal to `word`.
pub fn listed(list: &[&'static str], word: &str) -> Option<&'static str> {
    list.iter().copied().find(|entry| *entry == word)
}

/// The constant equal to `word`, else [`OTHER`].
pub fn kind(word: &str) -> &'static str {
    KINDS
        .iter()
        .find_map(|list| listed(list, word))
        .unwrap_or(OTHER)
}
