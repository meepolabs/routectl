#!/usr/bin/env bash
# The fixture MCP server every driver hands its client on an mcp-tools case.
#
# Sourced by lib/common.sh, never executed. The server is stub_mcp.py, run
# over stdio by `python3`, which the image already carries. HOW a client
# learns of it is that client's own mechanism and lives in its driver; what
# is the same for every client lives here: the server's name and command,
# the `mcpServers` file two of the clients read, and what must hold once the
# client has ended.

DRIVER_MCP_SERVER="fixture"
DRIVER_MCP_COMMAND="python3"
DRIVER_MCP_STUB="$DRIVERS_DIR/stub_mcp.py"

# Basename of the daemon's trace inside the run workspace: a REPLICA of
# `TRACE` in scripts/capture_driver.sh, which the drivers self-test welds.
DRIVER_TRACE_RECORD="trace.log"

# Seconds the server may take to exit once its client has closed its stdin.
DRIVER_MCP_EXIT_SECONDS=3

# Whether the case needs the server.
# args: <case-file>
driver_case_wants_mcp() {
  [ "$(driver_case_field "$1" wire_pattern)" = mcp-tools ]
}

# Write the `mcpServers` JSON file Claude Code and pi both read. A third
# argument is the server's `exposure`, a key only pi has.
# args: <path> [exposure]
driver_write_mcp_servers() {
  python3 - "$1" "$DRIVER_MCP_SERVER" "$DRIVER_MCP_COMMAND" "$DRIVER_MCP_STUB" "${2:-}" <<'PY'
import json
import sys

path, name, command, stub, exposure = sys.argv[1:6]
server = {"command": command, "args": [stub]}
if exposure:
    server["exposure"] = exposure
with open(path, "w", encoding="utf-8") as fh:
    json.dump({"mcpServers": {name: server}}, fh, indent=2, sort_keys=True)
    fh.write("\n")
PY
}

# Fail when the server is still running. The client owns it, so it must die
# with the client; it is identified by the stub script's own path and never
# signalled.
driver_require_mcp_server_gone() {
  local leftover waited=0
  leftover="$(driver_processes_matching "$DRIVER_MCP_STUB")"
  while [ -n "$leftover" ] && [ "$waited" -lt "$DRIVER_MCP_EXIT_SECONDS" ]; do
    sleep 1
    waited=$((waited + 1))
    leftover="$(driver_processes_matching "$DRIVER_MCP_STUB")"
  done
  [ -z "$leftover" ] ||
    driver_die "the MCP stub process outlived the client that spawned it (pid(s): $(printf '%s' "$leftover" | tr '\n' ' '))" 1
}

# Fail unless some request of the run shows one of the server's tools
# offered, called, and that call's result sent back. A client can exit 0
# without ever connecting to the server, and a model can answer without
# calling the tool it was offered; neither session says anything about MCP
# tools. The verifier's reason names the step that is missing.
driver_require_mcp_round_trip() {
  local reason
  reason="$(python3 "$DRIVERS_DIR/lib/verify_pattern.py" --trace \
    "$ROUTECTL_DRIVER_RUN/$DRIVER_TRACE_RECORD" mcp-tools 2>&1)" ||
    driver_die "the session is no evidence about MCP: $reason" 1
}

# What every driver runs once its client has ended; nothing on a case that
# does not use the server.
# args: <case-file>
driver_check_mcp_session() {
  driver_case_wants_mcp "$1" || return 0
  driver_require_mcp_server_gone
  driver_require_mcp_round_trip
}
