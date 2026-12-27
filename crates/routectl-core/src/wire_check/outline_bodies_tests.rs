//! One synthetic request per client format, each with the shapes that format
//! really carries.

use serde_json::{Value, json};

use crate::wire_check::lane::IngressDialect;

/// The model every body names.
pub const MODEL: &str = "arn:aws:bedrock:us-east-1:918273645546:application-inference-profile/x1";

/// The body for `dialect`.
pub fn body_of(dialect: IngressDialect) -> Value {
    match dialect {
        IngressDialect::Anthropic => anthropic(),
        IngressDialect::Chat => chat(),
        IngressDialect::Responses => responses(),
    }
}

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "account_id": {"type": "string", "enum": ["gold", "silver"], "pattern": "^ACME-[0-9]+$"},
            "owner": {"$ref": "#/$defs/Owner"}
        },
        "required": ["account_id"],
        "$defs": {"Owner": {"type": "object", "description": "the owner"}}
    })
}

/// A Messages request.
pub fn anthropic() -> Value {
    json!({
        "model": MODEL,
        "max_tokens": 32000,
        "stream": true,
        "metadata": {"user_id": "user_77", "format": "team-red"},
        "thinking": {"type": "enabled", "budget_tokens": 4096, "display": "summarized"},
        "output_config": {"effort": "high", "format": {"type": "json_schema", "schema": schema()}},
        "context_management": {"edits": [
            {"type": "clear_tool_uses_20250919", "trigger": {"type": "input_tokens", "value": 9}}
        ]},
        "tool_choice": {"type": "tool", "name": "lookup_account"},
        "mcp_servers": [{"type": "url", "url": "https://mcp.example.com", "name": "crm",
                         "authorization_token": "tok-1"}],
        "headers": {"x-team": "red"},
        "house_rule": {"level": "strict"},
        "system": [
            {"type": "text", "text": "You are a helper."},
            {"type": "text", "text": "House rules.", "cache_control": {"type": "ephemeral", "ttl": "1h"}}
        ],
        "tools": [
            {"name": "lookup_account", "description": "Finds an account.", "input_schema": schema(),
             "input_examples": [{"account_id": "ACME-1", "type": "text"}],
             "cache_control": {"type": "ephemeral"}},
            {"type": "custom", "name": "close_account", "description": "Closes it.",
             "input_schema": schema(), "strict": true, "x_team": "red"},
            {"type": "web_search_20250305", "name": "web_search", "max_uses": 5,
             "allowed_domains": ["example.com"],
             "user_location": {"type": "approximate", "city": "Bern"}}
        ],
        "messages": [
            {"role": "user", "content": "Look at this account."},
            {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "Let me see.", "signature": "c2ln"},
                {"type": "redacted_thinking", "data": "b3BhcXVl"},
                {"type": "text", "text": "Looking.",
                 "citations": [{"type": "char_location", "cited_text": "abc"}]},
                {"type": "tool_use", "id": "toolu_1", "name": "lookup_account",
                 "input": {"account_id": "ACME-1", "type": "text"}},
                {"type": "server_tool_use", "id": "srvtoolu_1", "name": "web_search",
                 "input": {"query": "acme"}},
                {"type": "web_search_tool_result", "tool_use_id": "srvtoolu_1", "content": [
                    {"type": "web_search_result", "url": "https://example.com/a", "title": "A",
                     "encrypted_content": "ZW5j"}
                ]}
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "is_error": true, "content": [
                    {"type": "text", "text": "not found"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png",
                                                 "data": "iVBORw0KGgo="}}
                ]},
                {"type": "tool_result", "tool_use_id": "toolu_2", "content": "plain"},
                {"type": "document", "title": "Contract", "context": "signed",
                 "source": {"type": "url", "url": "https://example.com/c.pdf"},
                 "cache_control": {"type": "ephemeral"}},
                {"type": "text", "text": "And now?", "x_note": "n"}
            ]}
        ]
    })
}

/// A Chat Completions request.
pub fn chat() -> Value {
    json!({
        "model": MODEL,
        "max_completion_tokens": 900,
        "temperature": 0.25,
        "stream": true,
        "stream_options": {"include_usage": true},
        "user": "user_77",
        "metadata": {"team": "red"},
        "stop": ["END"],
        "logit_bias": {"50256": -100},
        "tool_choice": {"type": "function", "function": {"name": "lookup_account"}},
        "response_format": {"type": "json_schema",
                            "json_schema": {"name": "answer", "schema": schema()}},
        "tools": [
            {"type": "function", "function": {"name": "lookup_account",
             "description": "Finds an account.", "parameters": schema(), "strict": true}},
            {"type": "custom", "custom": {"name": "run_query", "description": "Runs it.",
             "format": {"type": "grammar", "grammar": {"syntax": "lark", "definition": "start: A"}}}}
        ],
        "functions": [{"name": "old_lookup", "description": "Old.", "parameters": schema()}],
        "function_call": {"name": "old_lookup"},
        "messages": [
            {"role": "system", "content": "Be brief."},
            {"role": "user", "name": "dana", "content": [
                {"type": "text", "text": "What is this?"},
                {"type": "image_url", "image_url": {"url": "https://example.com/a.png", "detail": "low"}},
                {"type": "input_audio", "input_audio": {"data": "UklGRg==", "format": "wav"}},
                {"type": "file", "file": {"filename": "contract.pdf", "file_data": "JVBERi0="}}
            ]},
            {"role": "assistant", "content": null, "reasoning_content": "Hm.", "tool_calls": [
                {"id": "call_1", "type": "function",
                 "function": {"name": "lookup_account", "arguments": "{\"account_id\":\"ACME-1\"}"}},
                {"id": "call_2", "type": "custom", "custom": {"name": "run_query", "input": "A"}}
            ]},
            {"role": "tool", "tool_call_id": "call_1", "content": "not found"},
            {"role": "assistant", "content": "", "refusal": "I cannot.",
             "function_call": {"name": "old_lookup", "arguments": "{}"}},
            {"role": "function", "name": "old_lookup", "content": "gone"}
        ]
    })
}

/// A Responses request.
pub fn responses() -> Value {
    json!({
        "model": MODEL,
        "instructions": "You are a coding helper.",
        "stream": true,
        "store": false,
        "include": ["reasoning.encrypted_content"],
        "reasoning": {"effort": "high", "summary": "auto"},
        "text": {"verbosity": "low",
                 "format": {"type": "json_schema", "name": "answer", "schema": schema()}},
        "client_metadata": {"x-installation-id": "inst-1"},
        "prompt_cache_key": "thread-1",
        "prompt": {"id": "pmpt_1", "variables": {"customer": "Dana"}},
        "tool_choice": "auto",
        "tools": [
            {"type": "function", "name": "shell", "description": "Runs a command.",
             "parameters": schema(), "strict": false},
            {"type": "custom", "name": "apply_patch", "description": "Edits files.",
             "format": {"type": "grammar", "syntax": "lark", "definition": "start: A"}},
            {"type": "namespace", "name": "crm", "tools": [
                {"type": "function", "name": "find", "parameters": schema()}
            ]},
            {"type": "web_search", "external_web_access": true},
            {"type": "mcp", "server_label": "crm", "server_url": "https://mcp.example.com",
             "headers": {"x-team": "red"}, "require_approval": "never"}
        ],
        "input": [
            {"type": "message", "id": "m0", "role": "developer",
             "content": [{"type": "input_text", "text": "Sandbox notes."}]},
            {"role": "user", "content": "Short form."},
            {"type": "message", "role": "user", "content": [
                {"type": "input_text", "text": "Look."},
                {"type": "input_image", "image_url": "https://example.com/a.png", "detail": "low"},
                {"type": "input_file", "filename": "contract.pdf", "file_data": "JVBERi0="}
            ]},
            {"type": "reasoning", "id": "rs_1", "encrypted_content": "ZW5j",
             "summary": [{"type": "summary_text", "text": "Thought."}]},
            {"type": "message", "role": "assistant", "phase": "commentary", "status": "completed",
             "content": [{"type": "output_text", "text": "Calling.",
                          "annotations": [{"type": "url_citation", "url": "https://example.com"}]}]},
            {"type": "function_call", "call_id": "call_1", "name": "shell", "namespace": "crm",
             "arguments": "{\"command\":\"ls\"}"},
            {"type": "function_call_output", "call_id": "call_1", "output": "a.txt"},
            {"type": "custom_tool_call", "call_id": "call_2", "name": "apply_patch", "input": "+a"},
            {"type": "custom_tool_call_output", "call_id": "call_2",
             "output": [{"type": "input_text", "text": "done"}]},
            {"type": "web_search_call", "id": "ws_1", "status": "completed",
             "action": {"type": "search", "query": "acme"}},
            {"type": "additional_tools", "tools": [{"type": "function", "name": "late"}]}
        ]
    })
}

fn pick(sizes: &[usize], turn: usize) -> usize {
    sizes.iter().copied().cycle().nth(turn).unwrap_or_default()
}

/// A coding session of a hundred messages with twenty tools of the sizes of
/// the recorded client request `tools-multiturn-01`.
pub fn ordinary_session() -> Value {
    let sizes = [
        (6926, 1416),
        (9825, 1423),
        (2924, 958),
        (167, 206),
        (106, 119),
        (1094, 552),
        (3220, 692),
        (1923, 481),
        (619, 940),
        (1830, 740),
        (574, 1555),
        (3396, 1392),
        (778, 592),
        (1417, 327),
        (2146, 573),
        (732, 214),
        (998, 119),
        (1049, 432),
        (378, 366),
        (2243, 1095),
    ];
    let tools: Vec<Value> = sizes
        .iter()
        .map(|(description, schema)| {
            json!({"name": "a", "description": "a".repeat(*description),
                   "input_schema": {"type": "object", "title": "a".repeat(*schema)}})
        })
        .collect();
    let mut messages = vec![json!({"role": "user", "content": [
        {"type": "text", "text": "a".repeat(9000)}, {"type": "text", "text": "a"}]})];
    for turn in 0_usize..49 {
        let call = json!({"type": "tool_use", "id": "a", "name": "a",
                          "input": {"a": "a".repeat(pick(&[40, 300, 90, 2000, 60], turn))}});
        let result = json!({"type": "tool_result", "tool_use_id": "a",
                            "content": "a".repeat(pick(&[900, 30, 5000, 200, 20_000, 1500, 70], turn))});
        let mut said = Vec::new();
        if turn % 3 == 0 {
            said.push(json!({"type": "thinking", "thinking": "a", "signature": "a".repeat(400)}));
        }
        if turn % 2 == 0 {
            said.push(json!({"type": "text", "text": "a"}));
        }
        said.push(call.clone());
        let mut back = vec![result.clone()];
        if turn % 11 == 0 {
            said.push(call);
            back.push(result);
        }
        if turn == 48 {
            back.push(json!({"type": "text", "text": "a", "cache_control": {"type": "ephemeral"}}));
        }
        messages.push(json!({"role": "assistant", "content": said}));
        messages.push(json!({"role": "user", "content": back}));
    }
    messages.push(json!({"role": "system", "content": "a"}));
    json!({
        "model": "m", "max_tokens": 1, "stream": true, "metadata": {"user_id": "a"},
        "thinking": {"type": "adaptive"}, "output_config": {"effort": "high"},
        "context_management": {"edits": [{"type": "clear_thinking_20251015", "keep": "all"}]},
        "system": [{"type": "text", "text": "a"}, {"type": "text", "text": "a".repeat(28_000),
                    "cache_control": {"type": "ephemeral"}}],
        "tools": tools, "messages": messages
    })
}
