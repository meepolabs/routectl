#!/usr/bin/env python3
"""Check that a staged fixture's captured bytes exhibit the wire pattern it claims.

`meta.wire_pattern` is otherwise a RECORDED claim: a case asking for tools
only passes a permission flag to the client, so a `tool-use-multiturn`
fixture with zero tool calls lands, scrubs clean, and is then asserted by
the replay harness as evidence of a shape it never carried. This module is
the predicate side of that claim -- one predicate per pattern token in
`validate_case.py`'s `WIRE_PATTERNS`, read off the fixture's own captured
bytes.

Invoked at the two promotion boundaries: `capture_fixtures.sh`'s
`write_fixture` in driver mode (after the scrub `--check`, before the
promoting `mv`) and `promote_fixture.sh` on the staged copy. A refusal
discards the fixture rather than landing it.

Every predicate keys on the INGRESS side only. That is what stops it
becoming a per-provider shape parser: the case controls what the client
sends, not what any provider dialect the request is translated into looks
like.

Ingress side does not mean Anthropic side. A body-census predicate reads
whichever turn list the captured body actually carries -- `messages` for
the Anthropic and chat-completions shapes, `input` for the Responses
shape -- so one census answers for every ingress dialect. `baseline` is
the deliberate exception: it is ANTHROPIC-ONLY and refuses a claim on any
other ingress dialect by name, because the floor request of a
non-Anthropic client carries structurally non-configurable tools and a
per-dialect tool-count floor would pin a client VERSION into a predicate.

Evidence sources, and no others:
  structural.txt      the ingress structural summary line (baseline,
                      thinking, cache-breakpoints)
  ingress_request.json  the captured inbound body (tool-use-multiturn,
                      large-context, mcp-tools, effort, model-switch)
  meta.json + case    `effort` only: the level the body must carry is the
                      `knobs.effort` of the case meta.json's `case_id`
                      names, read from scripts/drivers/cases/; the
                      ingress line's `id` picks the one body carrier

The structural-line predicates are a port of the Rust reference logic in
crates/routectl-cli/tests/wire_pattern_weld.rs. Two properties of that
port are load-bearing and are asserted in scripts/drivers.test.sh: token
parsing is exact on the `key=value` name, and the ingress line is selected
by its `direction` token rather than by position.

Usage:
  verify_pattern.py <fixture-dir> <pattern>
  verify_pattern.py --structural-line <pattern>   # line on stdin
  verify_pattern.py --applies <pattern> <dialect> <driver>

The second mode exists for the shared classification set that the Rust
reference logic reads from the same file: a classification record is one
structural line, so feeding one through the same code path the fixture mode
uses is what makes a Python/Rust disagreement observable.

The third mode reads pattern_applicability.tsv beside this file: the
(pattern, ingress dialect, driver) combinations whose captures can never
show the pattern, each with its reason. capture_driver.sh asks it before
the capture rig runs and records a listed combination as not checked
rather than as refused.

Exit codes: 0 the fixture exhibits the pattern (`--applies`: the pattern
can appear on that dialect from that driver), 1 it does not (reason on
stderr), 2 usage error or an unreadable applicability table, 4
(`--applies` only) the pattern cannot appear there (reason on stdout).
"""

import json
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))

# The ingress structural summary and the captured inbound body. Driver
# mode already refuses a fixture missing either request-side structural
# summary, so an absent structural line here means a fixture that was
# never promotable.
STRUCTURAL_FILE = "structural.txt"
INGRESS_BODY_FILE = "ingress_request.json"
META_FILE = "meta.json"

# Resolved from this file's own location, the same way the drivers find
# their case: the fixture names its case by id only.
CASES_DIR = os.path.join(HERE, "..", "cases")

# Both spellings of "thinking off". The real client sends
# `thinking: {"type": "disabled"}`, which the summary renders as the
# explicit token `thinking_shape=disabled` rather than as an absent field,
# so a predicate that only knew the absent form would read a disabled
# block as an active one.
INACTIVE_THINKING_SHAPES = ("", "disabled")

# The ingress dialect token `baseline` is scoped to, as the ingress
# structural line's own `id` field spells it (IngressAdapter::id()). A
# client speaking another dialect offers tools its own runtime requires
# rather than tools a case permitted, so `tools_len == 0` describes a
# request that client cannot send; keying the floor on a measured
# per-client tool count would pin a client VERSION into a predicate and
# lie at that client's next release.
ANTHROPIC_INGRESS_ID = "anthropic"

# The turn-list keys a captured ingress body can carry, and the item /
# block types each dialect spells a tool call and a tool result with. The
# census picks the list by which key the body ACTUALLY carries: the claimed
# dialect lives in meta.json beside the wire_pattern claim, so gating one
# claim on the other would verify nothing. Responses spells a freeform
# (grammar-constrained) tool's pair as `custom_tool_call` /
# `custom_tool_call_output`; Codex's code-mode `exec` tool is freeform, so
# a Codex tool loop reaches the wire in that spelling.
ANTHROPIC_TURNS_KEY = "messages"
RESPONSES_TURNS_KEY = "input"
TURNS_KEYS = (ANTHROPIC_TURNS_KEY, RESPONSES_TURNS_KEY)
TOOL_CALL_TYPES = ("tool_use", "function_call", "custom_tool_call")
TOOL_RESULT_TYPES = ("tool_result", "function_call_output", "custom_tool_call_output")

# A `large-context` claim must mean the CONTEXT was large, not that the
# client's own preamble was. The floor is measured over the parsed body
# with its `tools` key removed, re-serialized compactly as UTF-8: tool
# declarations are sent on every request once tools are enabled, so
# counting them would let a body with no context in it clear the floor.
# The case's padding reaches the wire as tool results, which land in the
# turns, so this measure still counts it in full.
MIN_LARGE_CONTEXT_BYTES = 128 * 1024

# The row text _driver_write_filler in lib/common.sh writes. A non-tool
# body over the floor that carries none of it is large for some other
# reason than the case's padding, and does not exhibit the case's shape.
FILLER_ROW = re.compile(r"row \d{6,} synthetic filler for large-context capture")

# The reverse of the product's effort -> thinking-budget table, copied from
# level_from_budget in crates/routectl-providers/src/effort.rs: an
# Anthropic client that sends `thinking.budget_tokens` and no
# `output_config.effort` reaches a translating egress as the level whose
# band holds the budget. scripts/drivers.test.sh reads that function's
# match arms as text and asserts they equal this table. `None` as an upper
# bound is the open-ended last band.
BUDGET_BANDS = (
    (0, 0, "none"),
    (1, 512, "minimal"),
    (513, 1024, "low"),
    (1025, 8192, "medium"),
    (8193, 24576, "high"),
    (24577, 32768, "xhigh"),
    (32769, None, "max"),
)

# The alias the second half of a model-switch case asks for. The first
# turn asks `switch-from`; only a later request, which carries the earlier
# assistant reply as history, can ask for this one.
SWITCH_TARGET_MODEL = "switch-target"

# Where a pattern cannot appear on the wire; see the file's own header.
APPLICABILITY_FILE = os.path.join(HERE, "pattern_applicability.tsv")
APPLICABILITY_FIELDS = 4
ANY = "*"
NOT_APPLICABLE = 4

# The effort value that asks for no reasoning on the OpenAI dialects.
INACTIVE_EFFORTS = ("none",)

# Pattern tokens deliberately absent from the predicate table: they have a
# closed-set entry and no case, so no fixture can claim one yet. Listed
# rather than silently missing, because a missing predicate is what this
# module exists to prevent. Empty today -- every token in the vocabulary
# has a predicate -- but kept as a real tuple rather than deleted, since
# the next pattern added to the vocabulary needs somewhere to land while
# its predicate is still being written.
# --- BEGIN DEFERRED_PATTERNS ---
DEFERRED_PATTERNS = ()
# --- END DEFERRED_PATTERNS ---


class PatternError(Exception):
    """A fixture whose captured bytes do not exhibit its claimed pattern."""


class ApplicabilityError(Exception):
    """An applicability table this module cannot read as written."""


def token_value(line, key):
    """Value of the `key=value` token named `key`, or None.

    Token-exact by construction: a substring search for `thinking_shape=`
    also matches `output_thinking_shape=...`, which would let an unrelated
    field satisfy a clause about a missing one.
    """
    for token in line.split():
        name, sep, value = token.partition("=")
        if sep and name == key:
            return value
    return None


def ingress_line(structural):
    """The ingress structural line, selected by its `direction` token
    rather than by position -- the file's line order is a capture
    convention, not a guarantee."""
    for line in structural.splitlines():
        direction = token_value(line, "direction")
        if direction is not None and direction.strip('"') == "ingress":
            return line
    return None


def _read_ingress_line(fixture_dir):
    path = os.path.join(fixture_dir, STRUCTURAL_FILE)
    try:
        with open(path, encoding="utf-8") as handle:
            structural = handle.read()
    except OSError as exc:
        raise PatternError(f"unreadable {STRUCTURAL_FILE}: {exc}") from exc
    line = ingress_line(structural)
    if line is None:
        raise PatternError(f'{STRUCTURAL_FILE} carries no direction="ingress" line')
    return line


def _ingress_body_path(fixture_dir):
    path = os.path.join(fixture_dir, INGRESS_BODY_FILE)
    if not os.path.isfile(path):
        raise PatternError(f"no {INGRESS_BODY_FILE}; the capture recorded no ingress body")
    return path


def _read_ingress_body(fixture_dir):
    path = _ingress_body_path(fixture_dir)
    try:
        with open(path, encoding="utf-8") as handle:
            body = json.load(handle)
    except OSError as exc:
        raise PatternError(f"unreadable {INGRESS_BODY_FILE}: {exc}") from exc
    except UnicodeDecodeError as exc:
        raise PatternError(f"{INGRESS_BODY_FILE} is not valid UTF-8: {exc}") from exc
    except json.JSONDecodeError as exc:
        raise PatternError(f"{INGRESS_BODY_FILE} is not valid JSON: {exc}") from exc
    if not isinstance(body, dict):
        raise PatternError(f"{INGRESS_BODY_FILE} is not a JSON object")
    return body


def _count_token(line, key):
    raw = token_value(line, key)
    if raw is None:
        raise PatternError(f"{key} token absent")
    try:
        return int(raw)
    except ValueError as exc:
        raise PatternError(f"{key}={raw} is not a count") from exc


# ---------------------------------------------------------------------
# Structural-line predicates (ported; see the module docstring)
# ---------------------------------------------------------------------


def line_is_baseline(line):
    # The dialect scope is checked FIRST and by name. A non-Anthropic
    # client's floor request carries tools its own runtime requires, so
    # reporting `tools_len=8, want 0` would describe the refusal as a
    # capture defect when it is a scope statement.
    dialect = token_value(line, "id")
    if dialect is None:
        raise PatternError("id token absent; baseline is Anthropic-only and cannot be scoped")
    dialect = dialect.strip('"')
    if dialect != ANTHROPIC_INGRESS_ID:
        raise PatternError(
            f"ingress dialect {dialect!r} is not {ANTHROPIC_INGRESS_ID!r}; "
            "baseline is Anthropic-only, because another client's floor request "
            "carries tools it does not choose and a per-dialect tool-count floor "
            "would pin that client's version into this predicate"
        )

    tools_len = _count_token(line, "tools_len")
    if tools_len != 0:
        raise PatternError(f"tools_len={tools_len}, want 0")

    shape = token_value(line, "thinking_shape")
    if shape is not None and shape not in INACTIVE_THINKING_SHAPES:
        raise PatternError(f"thinking_shape={shape} is active")

    cache_control_count = _count_token(line, "cache_control_count")
    if cache_control_count != 0:
        raise PatternError(f"cache_control_count={cache_control_count}, want 0")


def line_is_thinking(line):
    shape = token_value(line, "thinking_shape")
    if shape is None:
        raise PatternError("thinking_shape token absent")
    if shape in INACTIVE_THINKING_SHAPES:
        raise PatternError(f"thinking_shape={shape!r} is not an active thinking block")


def line_is_cache_breakpoints(line):
    count = _count_token(line, "cache_control_count")
    if count < 1:
        raise PatternError(f"cache_control_count={count}, want at least 1")


# The three predicates a structural line alone decides. The body-census
# predicates below need the captured body and so are absent here -- and from
# the shared classification set.
STRUCTURAL_PREDICATES = {
    "baseline": line_is_baseline,
    "thinking": line_is_thinking,
    "cache-breakpoints": line_is_cache_breakpoints,
}


# ---------------------------------------------------------------------
# Ingress-body census predicates
# ---------------------------------------------------------------------


def _content_blocks(turn):
    content = turn.get("content")
    if not isinstance(content, list):
        return []
    return [block for block in content if isinstance(block, dict)]


def _carries_tool_call(turn):
    # A Responses input item IS the call: `{"type": "function_call", ...}`
    # carries no role, so a role gate applied to it would read every
    # Responses tool loop as no tool loop at all.
    if turn.get("type") in TOOL_CALL_TYPES:
        return True
    if turn.get("role") != "assistant":
        return False
    if any(block.get("type") in TOOL_CALL_TYPES for block in _content_blocks(turn)):
        return True
    calls = turn.get("tool_calls")
    return isinstance(calls, list) and bool(calls)


def _carries_tool_result(turn):
    if turn.get("type") in TOOL_RESULT_TYPES:
        return True
    if turn.get("role") == "tool":
        return True
    return any(block.get("type") in TOOL_RESULT_TYPES for block in _content_blocks(turn))


def _turn_list(body):
    """The turn list the captured body carries, and the key that held it.

    Selected by which key is PRESENT rather than by any recorded dialect
    claim: `meta.ingress_kind` sits beside the `wire_pattern` claim this
    module exists to check, so reading one to decide the other would
    verify a body against its own label.

    A body carrying MORE THAN ONE turn-list key is refused rather than
    resolved by precedence. No dialect emits two, so such a body is
    hand-edited or hybrid, and picking one list would let the pattern be
    satisfied by turns the other key contradicts -- a gate that reads
    around ambiguity instead of failing closed on it.
    """
    present = [key for key in TURNS_KEYS if key in body]
    if len(present) > 1:
        raise PatternError(
            "the ingress body carries more than one turn list "
            f"({', '.join(present)}); no dialect emits two, so which one "
            "the claim refers to is ambiguous"
        )
    for key in TURNS_KEYS:
        turns = body.get(key)
        if isinstance(turns, list) and turns:
            return turns, key
    raise PatternError(
        "the ingress body carries no turn list under any of "
        f"{', '.join(TURNS_KEYS)}"
    )


def _tool_use_multiturn(fixture_dir):
    """A turn carrying a tool-call AND a LATER turn carrying its result.

    An offered `tools` array is not this pattern: the client offers its
    tool list on every request once tools are permitted, so a tools-array
    check would be satisfied by the baseline fixture. What no single-turn
    capture can produce is the RESENT pair -- the client only puts a tool
    call and its result on the wire when a later turn replays the earlier
    exchange.

    One census over every ingress dialect: the pair is spelled as an
    assistant `tool_use` block plus a `tool_result` block in the Anthropic
    shape, as a `tool_calls` array plus a `role: "tool"` turn in the
    chat-completions shape, and as `function_call` / `function_call_output`
    (or `custom_tool_call` / `custom_tool_call_output`) input items in the
    Responses shape. The ORDER clause is the same in all three, which is
    why they share one predicate rather than branching.
    """
    turns, turns_key = _turn_list(_read_ingress_body(fixture_dir))

    for index, turn in enumerate(turns):
        if not isinstance(turn, dict) or not _carries_tool_call(turn):
            continue
        for later in turns[index + 1 :]:
            if isinstance(later, dict) and _carries_tool_result(later):
                return
        raise PatternError(
            f"{turns_key}[{index}] carries a tool call but no later turn carries a tool result"
        )

    raise PatternError(f"no {turns_key} turn carries a tool-call")


def _offered_tool_names(body):
    """Every tool name the ingress body offers, across dialects.

    The Anthropic and Responses shapes spell an offered tool as
    `{"name": ...}` directly; the chat-completions shape nests it under
    `{"type": "function", "function": {"name": ...}}`. Reads whichever
    shape is present rather than gating on a recorded dialect claim, for
    the same reason `_turn_list` does.
    """
    tools = body.get("tools")
    if not isinstance(tools, list):
        return []
    names = []
    for entry in tools:
        if not isinstance(entry, dict):
            continue
        name = entry.get("name")
        if isinstance(name, str):
            names.append(name)
            continue
        function = entry.get("function")
        if isinstance(function, dict) and isinstance(function.get("name"), str):
            names.append(function["name"])
    return names


def _is_namespaced_mcp_tool_name(name):
    """Whether `name` is in the server-namespaced MCP shape
    `mcp__<server>__<tool>`, as observed on the wire for a client
    configured with `--mcp-config`.

    Keyed on SHAPE, never on a count: a tools-enabled request offers its
    built-ins on every request once tools are permitted, so a count or a
    bare presence-of-tools check would be satisfied by a fixture that never
    configured an MCP server at all.
    """
    if not isinstance(name, str):
        return False
    parts = name.split("__")
    return len(parts) >= 3 and parts[0] == "mcp" and all(parts[1:])


def _mcp_tools(fixture_dir):
    names = _offered_tool_names(_read_ingress_body(fixture_dir))
    if not names:
        raise PatternError("the ingress body offers no tools")
    if any(_is_namespaced_mcp_tool_name(name) for name in names):
        return
    raise PatternError(
        "no offered tool name is server-namespaced (mcp__<server>__<tool>); "
        f"offered names: {names!r}"
    )


def _non_tool_body_text(body):
    rest = {key: value for key, value in body.items() if key != "tools"}
    return json.dumps(rest, ensure_ascii=False, separators=(",", ":"))


def _large_context(fixture_dir):
    # The body is PARSED before it is measured: a truncated or non-JSON
    # capture is a pile of bytes, not a request, whatever its size.
    text = _non_tool_body_text(_read_ingress_body(fixture_dir))
    size = len(text.encode("utf-8"))
    if size < MIN_LARGE_CONTEXT_BYTES:
        raise PatternError(
            f"the ingress body without `tools` is {size} bytes, "
            f"under the {MIN_LARGE_CONTEXT_BYTES} byte non-tool floor"
        )
    if not FILLER_ROW.search(text):
        raise PatternError(
            f"the ingress body without `tools` is {size} bytes but carries no "
            "synthetic filler rows; the case's padding never reached the request"
        )


def _case_validator():
    """validate_case.py beside this file, imported only by the predicate
    that reads a case: every other predicate answers from the fixture
    alone, in trees that carry no case set."""
    if HERE not in sys.path:
        sys.path.insert(0, HERE)
    try:
        import validate_case
    except ImportError as exc:
        raise PatternError(f"validate_case.py is not beside {__file__}: {exc}") from exc
    return validate_case


def _read_meta_case_id(fixture_dir):
    path = os.path.join(fixture_dir, META_FILE)
    try:
        with open(path, encoding="utf-8") as handle:
            meta = json.load(handle)
    except FileNotFoundError as exc:
        raise PatternError(f"no {META_FILE}; the fixture names no case") from exc
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise PatternError(f"unreadable {META_FILE}: {exc}") from exc
    case_id = meta.get("case_id") if isinstance(meta, dict) else None
    if not isinstance(case_id, str) or not case_id:
        raise PatternError(f"{META_FILE} carries no case_id; the expected level is unknown")
    # The id names a file under CASES_DIR, so its charset is checked before
    # it is joined onto a path.
    if not _case_validator().ID_RE.match(case_id):
        raise PatternError(f"{META_FILE} case_id {case_id!r} is not a case id")
    return case_id


def _expected_effort(fixture_dir):
    case_id = _read_meta_case_id(fixture_dir)
    validate_case = _case_validator()
    try:
        case = validate_case.validate(os.path.join(CASES_DIR, f"{case_id}.json"))
    except validate_case.CaseError as exc:
        raise PatternError(f"case {case_id!r}: {exc}") from exc
    level = case["knobs"]["effort"]
    if level is None:
        raise PatternError(f"case {case_id!r} sets no effort level; there is nothing to compare")
    return level


def level_from_budget(budget):
    for low, high, level in BUDGET_BANDS:
        if budget >= low and (high is None or budget <= high):
            return level
    raise PatternError(f"thinking.budget_tokens={budget} is in no band")


def _chat_effort(body):
    """The effort the chat-completions ingress reads, and where it was found.

    A nested `reasoning.effort` KEY is authoritative whatever its value:
    the ingress fills the nested key from a top-level `reasoning_effort`
    only when the key is missing, so a nested null or non-string leaves
    no effort even beside a top-level level.
    """
    reasoning = body.get("reasoning")
    if isinstance(reasoning, dict) and "effort" in reasoning:
        nested = reasoning["effort"]
        return (nested, "reasoning.effort") if isinstance(nested, str) else None
    top = body.get("reasoning_effort")
    if isinstance(top, str):
        return top, "reasoning_effort"
    return None


def _responses_effort(body):
    """The effort the Responses ingress reads: the nested `reasoning.effort`
    string only. A top-level `reasoning_effort` is not a Responses field."""
    reasoning = body.get("reasoning")
    if isinstance(reasoning, dict) and isinstance(reasoning.get("effort"), str):
        return reasoning["effort"], "reasoning.effort"
    return None


def _anthropic_effort(body):
    """The effort an Anthropic ingress reads, and where it was found.

    `output_config.effort` is the explicit level. Without it, an enabled
    thinking block's `budget_tokens` is what a translating egress turns
    into a level, by band.
    """
    output_config = body.get("output_config")
    if isinstance(output_config, dict) and isinstance(output_config.get("effort"), str):
        return output_config["effort"], "output_config.effort"
    thinking = body.get("thinking")
    if not isinstance(thinking, dict) or thinking.get("type") != "enabled":
        return None
    budget = thinking.get("budget_tokens")
    if not isinstance(budget, int) or isinstance(budget, bool) or budget < 0:
        return None
    return level_from_budget(budget), f"thinking.budget_tokens={budget}"


# The one effort carrier each ingress dialect reads, keyed by the dialect
# id the ingress structural line records. A dialect missing here is
# refused, never resolved by trying another dialect's carrier: a field
# routectl's parser for that dialect ignores is not an effort it received.
EFFORT_CARRIERS = {
    "anthropic": (_anthropic_effort, "output_config.effort or an enabled thinking.budget_tokens"),
    "openai": (_chat_effort, "reasoning.effort or reasoning_effort"),
    "openai-responses": (_responses_effort, "reasoning.effort"),
}


def _ingress_dialect(fixture_dir):
    dialect = token_value(_read_ingress_line(fixture_dir), "id")
    if dialect is None:
        raise PatternError("the ingress structural line carries no id; the dialect is unknown")
    return dialect.strip('"')


def _effort(fixture_dir):
    """The body's effective effort level equals the case's `knobs.effort`.

    The level is read from the case the fixture's meta.json names, never
    from the claim beside it, and off the one carrier of the dialect the
    traced ingress parsed.
    """
    expected = _expected_effort(fixture_dir)
    dialect = _ingress_dialect(fixture_dir)
    carrier = EFFORT_CARRIERS.get(dialect)
    if carrier is None:
        raise PatternError(f"ingress dialect {dialect!r} has no known effort carrier")
    read_effort, carrier_names = carrier
    found = read_effort(_read_ingress_body(fixture_dir))
    if found is None:
        raise PatternError(
            f"the {dialect} ingress body carries no effort ({carrier_names})"
        )
    level, source = found
    if level != expected:
        raise PatternError(f"{source} gives effort {level!r}, the case asks for {expected!r}")


def _thinking(fixture_dir):
    """The request asks for reasoning, read off the traced dialect's carrier.

    Anthropic: an active thinking block on the ingress structural line. The
    OpenAI dialects have no thinking block; their request for reasoning is
    the effort the dialect's parser reads (the same carriers `effort` uses),
    and an effort of `none` asks for none.
    """
    dialect = _ingress_dialect(fixture_dir)
    if dialect == ANTHROPIC_INGRESS_ID:
        line_is_thinking(_read_ingress_line(fixture_dir))
        return
    carrier = EFFORT_CARRIERS.get(dialect)
    if carrier is None:
        raise PatternError(f"ingress dialect {dialect!r} has no known reasoning carrier")
    read_effort, carrier_names = carrier
    found = read_effort(_read_ingress_body(fixture_dir))
    if found is None:
        raise PatternError(f"the {dialect} ingress body requests no reasoning ({carrier_names})")
    level, source = found
    if level in INACTIVE_EFFORTS:
        raise PatternError(f"{source} is {level!r}, which requests no reasoning")


def _carries_assistant_turn(turns):
    return any(isinstance(turn, dict) and turn.get("role") == "assistant" for turn in turns)


def _model_switch(fixture_dir):
    """The request asks for the switch target AND replays an earlier reply.

    Either half alone is reachable without a switch: any multi-turn case
    carries history, and a first turn could name the target. Only a later
    request on the target model carries a reply the first model wrote.
    """
    body = _read_ingress_body(fixture_dir)
    model = body.get("model")
    if model != SWITCH_TARGET_MODEL:
        raise PatternError(f"ingress model is {model!r}, not {SWITCH_TARGET_MODEL!r}")
    turns, turns_key = _turn_list(body)
    if not _carries_assistant_turn(turns):
        raise PatternError(
            f"no {turns_key} turn has role assistant; the request carries no earlier reply"
        )


def _on_ingress_line(line_predicate):
    """Adapt a structural-line predicate to a fixture directory."""

    def check(fixture_dir):
        line_predicate(_read_ingress_line(fixture_dir))

    return check


# One entry per token in validate_case.py's WIRE_PATTERNS. A token with no
# entry here is refused rather than waved through, so adding a pattern to
# the closed set without a predicate cannot promote an unverified fixture.
#
# The sentinels bound the block that the cross-language weld in
# crates/routectl-cli/tests/wire_pattern_weld.rs parses as text; that weld
# is what makes an omission here red rather than merely unverified.
# --- BEGIN PREDICATES ---
PREDICATES = {
    "baseline": _on_ingress_line(line_is_baseline),
    "thinking": _thinking,
    "cache-breakpoints": _on_ingress_line(line_is_cache_breakpoints),
    "tool-use-multiturn": _tool_use_multiturn,
    "large-context": _large_context,
    "mcp-tools": _mcp_tools,
    "effort": _effort,
    "model-switch": _model_switch,
}
# --- END PREDICATES ---


def applicability_rows(path=APPLICABILITY_FILE):
    """Every (pattern, dialect, driver, reason) row of the table. A row that
    names no known pattern, has the wrong field count, or gives no reason is
    an error: a typo there would otherwise skip nothing and say nothing."""
    try:
        with open(path, encoding="utf-8") as handle:
            text = handle.read()
    except (OSError, UnicodeDecodeError) as exc:
        raise ApplicabilityError(f"unreadable {path}: {exc}") from exc
    rows = []
    for number, line in enumerate(text.splitlines(), 1):
        if not line.strip() or line.startswith("#"):
            continue
        fields = line.split("\t")
        if len(fields) != APPLICABILITY_FIELDS or not all(f.strip() == f and f for f in fields):
            raise ApplicabilityError(f"{path}:{number}: want {APPLICABILITY_FIELDS} non-empty tab-separated fields")
        if fields[0] not in PREDICATES:
            raise ApplicabilityError(f"{path}:{number}: unknown pattern {fields[0]!r}")
        rows.append(tuple(fields))
    return rows


def not_applicable_reason(pattern, dialect, driver, rows):
    """The reason `pattern` cannot appear on `dialect` from `driver`, or None."""
    for row_pattern, row_dialect, row_driver, reason in rows:
        if row_pattern != pattern:
            continue
        if row_dialect in (ANY, dialect) and row_driver in (ANY, driver):
            return reason
    return None


def verify(fixture_dir, pattern):
    """Raise PatternError unless the fixture at `fixture_dir` exhibits
    `pattern`."""
    predicate = PREDICATES.get(pattern)
    if predicate is None:
        raise PatternError(
            f"no predicate for wire_pattern {pattern!r} "
            f"(deferred: {', '.join(DEFERRED_PATTERNS)})"
        )
    if not os.path.isdir(fixture_dir):
        raise PatternError("not a fixture directory")
    predicate(fixture_dir)


def verify_structural_line(line, pattern):
    """Raise PatternError unless `line` exhibits `pattern`.

    Refuses a body-census pattern outright: a structural line cannot decide
    one, and answering "no" would read as a classification rather than as
    the wrong question.
    """
    predicate = STRUCTURAL_PREDICATES.get(pattern)
    if predicate is None:
        raise PatternError(
            f"{pattern!r} is not decided by a structural line "
            f"(structural: {', '.join(sorted(STRUCTURAL_PREDICATES))})"
        )
    predicate(line)


def _applies_main(pattern, dialect, driver):
    try:
        reason = not_applicable_reason(pattern, dialect, driver, applicability_rows())
    except ApplicabilityError as exc:
        print(f"verify_pattern: {exc}", file=sys.stderr)
        return 2
    if reason is None:
        return 0
    print(reason)
    return NOT_APPLICABLE


def main(argv):
    if len(argv) == 4 and argv[0] == "--applies":
        return _applies_main(*argv[1:])
    structural_mode = len(argv) == 2 and argv[0] == "--structural-line"
    if not structural_mode and len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2

    if structural_mode:
        pattern = argv[1]
        target = "the structural line on stdin"
    else:
        target, pattern = argv

    try:
        if structural_mode:
            verify_structural_line(sys.stdin.read(), pattern)
        else:
            verify(target, pattern)
    except PatternError as exc:
        print(f"verify_pattern: {target}: {pattern}: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
