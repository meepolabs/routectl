"""Run directories for the report tests, built only through real writers.

run.json goes through ledger.RunLedger (new / transition / write_atomic),
never by hand. Each cell's .cell-evidence/ is written by
scripts/drivers/lib/cell_evidence.py `finalize`, the entry point
capture_driver.sh calls, over a synthetic trace. health.json is either one
of the snapshots RECORDED from a real hermetic daemon (testdata/) copied
byte for byte, or that recording with rows edited; usage.json has the
daemon's usage shape (welded in test_evidence).
"""

from __future__ import annotations

import functools
import json
import os
import subprocess
import sys
from dataclasses import dataclass, field, replace
from typing import Any, Dict, FrozenSet, List, Optional, Sequence, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
WIRE_WATCH = os.path.dirname(HERE)
REPO = os.path.abspath(os.path.join(WIRE_WATCH, "..", ".."))
WRITER = os.path.join(REPO, "scripts", "drivers", "lib", "cell_evidence.py")
TESTDATA = os.path.join(WIRE_WATCH, "testdata")
sys.path.insert(0, WIRE_WATCH)

import evidence  # noqa: E402
import ledger  # noqa: E402
import matrix  # noqa: E402
from ledger import CapReason, CellSpec, CellState, ModelTier, RunIdentity, RunLedger, RunStop, Tokens  # noqa: E402

PATHS = matrix.Paths.from_root(REPO)
CASE = "plain-turn-01"


def styled(target: str) -> str:
    return f"\x1b[2m{target}\x1b[0m\x1b[2m:\x1b[0m"


def ingress_line(token: str) -> str:
    return (
        "2026-10-12T17:52:46.100000Z TRACE request{method=POST path=/v1/x}: "
        + styled("routectl_core::log_safe")
        + f' ingress request body ingress="{token}" body={{}} redact_prompts_enabled=false\n'
    )


def fidelity_line(learned: int = 0, unlocalized: int = 0) -> str:
    return (
        "2026-10-12T17:52:46.900000Z  INFO request{method=GET path=/status/health}: "
        + styled("routectl_cli::handlers::status::field_verdict_log")
        + f" envelope field verdict snapshot rc_field_verdicts_learned_total={learned}"
        + f" rc_parser_unlocalized_total={unlocalized}\n"
    )


def error_line(provider_kind: str, status: int, body: str) -> str:
    return (
        "2026-10-12T17:52:46.500000Z DEBUG request{}: "
        + styled("routectl_core::log_safe")
        + f' upstream error body provider_kind="{provider_kind}" provider="p" status={status} body={body}\n'
    )


def recorded(name: str) -> str:
    with open(os.path.join(TESTDATA, f"{name}.health.json"), encoding="utf-8") as handle:
        return handle.read()


def recorded_doc(name: str) -> dict:
    return json.loads(recorded(name))


# (provider, model, requests answered, requests that ended in an error)
Target = Tuple[Optional[str], Optional[str], int, int]


def _group(provider: Optional[str], model: Optional[str], ok: int, errors: int) -> dict:
    return {
        "alias": "a", "provider": provider, "model": model, "upstream": "u", "requests": ok + errors, "ok": ok,
        "errors": errors, "input_tokens": 3, "output_tokens": 1, "reasoning_tokens": 0, "cache_read_peak": 0,
        "cache_read_billed": 0, "cache_write_5m": 0, "cache_write_1h": 0, "server_tool_calls": 0, "stream_count": 0,
        "client_disconnect_total": 0, "cancelled_total": 0, "not_sent_total": 0, "errors_by_class": {},
        "cache_read_present": 0, "cache_write_tokens": 0, "cache_write_present": 0,
    }


def usage_text(ok: int = 1, request_errors: Optional[Dict[str, int]] = None, disconnected: int = 0,
               cancelled: int = 0, targets: Optional[Sequence["Target"]] = None,
               counts: Optional[Dict[str, int]] = None, not_sent: int = 0) -> str:
    """A /status/usage body in the daemon's current shape, for `ok` answered
    requests, the given error requests per class and the requests whose
    client left, that were cancelled or that were never sent; its key sets are welded to the
    daemon's DTOs in test_report. `targets` splits the answered and error
    requests over its groups (default: one target); `counts` sets further
    totals or observation counts."""
    by_class = dict(request_errors or {})
    errors = sum(by_class.values())
    totals = {
        "requests": ok + errors + disconnected + cancelled + not_sent, "ok": ok, "errors": errors, "input_tokens": 3,
        "output_tokens": 1, "reasoning_tokens": 0, "cache_read_billed": 0, "server_tool_calls": 0,
        "errors_by_class": by_class, "client_disconnect_total": disconnected, "cancelled_total": cancelled,
        "not_sent_total": not_sent, "cache_read_present": 0, "cache_write_tokens": 0, "cache_write_present": 0,
    }
    observation = {
        "from_ms": 0, "to_ms": 1, "wire_losses": 0, "translation_drops": 0, "local_refusals": 0,
        "field_repairs": 0, "missing_terminals": 0, "request_caused_failures": 0, "excluded_endpoint": 0,
        "excluded_model": 0, "excluded_target": 0, "excluded_probe_run": 0, "gap_rows": 0, "gap_dropped": 0,
        "complete": True,
    }
    for name, count in (counts or {}).items():
        (totals if name in totals else observation)[name] = count
    if targets is None:
        targets = [("p", "m", ok, errors)] if totals["requests"] else []
    data = {
        "window": "all", "from_ms": 0, "to_ms": 1, "totals": totals, "groups": [_group(*t) for t in targets],
        "observation": observation,
    }
    return json.dumps({
        "schema_version": evidence.USAGE_SCHEMA_VERSION,
        "as_of": "2026-10-12T17:52:46Z",
        "data": data,
        "unavailable": None,
    })


@dataclass
class CellPlan:
    """One cell: its ledger spec and what its evidence directory holds."""

    driver: str
    ingress: str
    lane: str
    model: str = "m"
    case: str = CASE
    connection_mode: str = "base-url"
    state: CellState = CellState.EXITED
    rc: Optional[int] = 5
    reason: Optional[str] = None
    detail: Optional[str] = None
    key_file: Optional[str] = None
    # None = no evidence directory at all.
    health: Optional[str] = None
    health_status: str = "ok"
    trace_ingress: Optional[str] = "same"
    errors: Tuple[str, ...] = ()
    # What usage.json counts: requests answered, and requests that ended in
    # an error at the client, per failure class.
    ok: int = 1
    request_errors: Dict[str, int] = field(default_factory=dict)
    disconnected: int = 0
    cancelled: int = 0
    not_sent: int = 0
    targets: Optional[Tuple[Target, ...]] = None
    counts: Dict[str, int] = field(default_factory=dict)
    learned: int = 0
    unlocalized: int = 0
    # None = no --driver-rc, so client_result.json records null.
    driver_rc: Optional[int] = 0
    # Evidence for a cell whose state is not EXITED: a stopped cell whose
    # writer still ran.
    stopped_evidence: bool = False
    # None = no --rig-rc, so client_result.json records null.
    rig_rc: Optional[int] = 1
    # Non-empty = `--rig-skipped`, as capture_driver.sh passes it when the
    # case's pattern cannot appear on the cell's dialect from its driver.
    rig_skipped: str = ""
    legs: Tuple[str, ...] = ()
    fixture_lane: str = "lane"
    tokens: Optional[Tokens] = None
    # Written to cells/<cell-id>.runner.log beside the cell dir, as run.py does.
    runner_log: Optional[str] = None
    extra_files: Dict[str, str] = field(default_factory=dict)

    @property
    def cell_id(self) -> str:
        return matrix.cell_id(_row(self), self.model, self.case)

    def spec(self) -> CellSpec:
        return CellSpec(
            id=self.cell_id, driver=self.driver, expected_ingress=self.ingress, lane=self.lane,
            connection_mode=self.connection_mode, providers=("p",), key_file=self.key_file,
            model=self.model, tier=ModelTier.PRIMARY, case=self.case,
        )


def _row(plan: CellPlan) -> matrix.CellRow:
    return matrix.CellRow(line=0, driver=plan.driver, expected_ingress=plan.ingress, lane=plan.lane,
                          connection_mode=plan.connection_mode, providers=("p",), key_file=None, sweep=())


def request_finished_lines(plan: CellPlan) -> str:
    """One line per request row the cell's usage.json counts."""
    outcomes = (["ok"] * plan.ok + ["upstream_error"] * sum(plan.request_errors.values())
                + ["client_disconnect"] * plan.disconnected + ["cancelled"] * plan.cancelled
                + ["gate_blocked"] * plan.not_sent)
    return "".join(
        "2026-10-12T17:52:46.400000Z  INFO request{method=POST path=/v1/x}: "
        + styled("routectl_cli::handlers::request_finished_log")
        + f' request finished request_id="r-{n}" operation=inference outcome={outcome}\n'
        for n, outcome in enumerate(outcomes, 1)
    )


def _trace(plan: CellPlan) -> str:
    token = plan.ingress if plan.trace_ingress == "same" else plan.trace_ingress
    out = ingress_line(token) if token else ""
    out += "".join(plan.errors)
    return out + request_finished_lines(plan) + fidelity_line(plan.learned, plan.unlocalized)


def write_evidence(cell_dir: str, plan: CellPlan) -> None:
    ev = os.path.join(cell_dir, evidence.EVIDENCE_DIRNAME)
    os.makedirs(ev)
    if plan.health_status == "ok":
        with open(os.path.join(ev, "health.json"), "w", encoding="utf-8") as handle:
            handle.write(plan.health or recorded("clean-control"))
    with open(os.path.join(ev, "usage.json"), "w", encoding="utf-8") as handle:
        handle.write(usage_text(plan.ok, plan.request_errors, plan.disconnected, plan.cancelled, plan.targets,
                                plan.counts, plan.not_sent))
    trace = os.path.join(cell_dir, "trace.log")
    with open(trace, "w", encoding="utf-8") as handle:
        handle.write(_trace(plan))
    argv = [
        sys.executable, "-I", WRITER, "finalize", "--dir", ev, "--trace", trace,
        "--snapshot", f"health={plan.health_status}", "--snapshot", "usage=ok",
        "--exit", str(plan.rc if plan.rc is not None else 0),
        "--lane", plan.lane, "--case", plan.case, "--expected-ingress", plan.ingress,
        "--connection-mode", plan.connection_mode, "--turns", "1", "--daemon-stop", "clean",
    ]
    if plan.driver_rc is not None:
        argv += ["--driver-rc", str(plan.driver_rc)]
    if plan.rig_rc is not None:
        argv += ["--rig-rc", str(plan.rig_rc)]
    if plan.rig_skipped:
        argv += ["--rig-skipped", plan.rig_skipped]
    subprocess.run(argv, check=True, capture_output=True, env={"PATH": os.environ.get("PATH", "")})
    os.remove(trace)
    for name, text in plan.extra_files.items():
        with open(os.path.join(ev, name), "w", encoding="utf-8") as handle:
            handle.write(text)


def fixture_leaf(plan: CellPlan) -> str:
    """The rig's driver-mode landing leaf, `<case>__<driver>__<config>`;
    welded to capture_driver.sh / capture_fixtures.sh in test_report."""
    return "__".join((plan.case, plan.driver[: -len(".sh")], plan.lane))


def write_legs(cell_dir: str, plan: CellPlan) -> None:
    if not plan.legs:
        return
    case_dir = os.path.join(cell_dir, plan.fixture_lane, fixture_leaf(plan))
    os.makedirs(case_dir)
    for name in plan.legs:
        with open(os.path.join(case_dir, name), "w", encoding="utf-8") as handle:
            handle.write("{}\n")


def _advance(led: RunLedger, plan: CellPlan) -> RunLedger:
    cid = plan.cell_id
    if plan.state is CellState.PENDING:
        return led
    if plan.state is CellState.NOT_RUN or (plan.state is CellState.CAP_REACHED and plan.reason != CapReason.SIZE.value):
        return led.transition(cid, plan.state, reason=plan.reason, detail=plan.detail)
    led = led.transition(cid, CellState.RUNNING)
    if plan.state is CellState.RUNNING:
        return led
    if plan.state is CellState.EXITED:
        led = led.transition(cid, CellState.EXITED, rc=plan.rc, detail=plan.detail)
        return led if plan.tokens is None else led.with_tokens(cid, plan.tokens)
    return led.transition(cid, plan.state, reason=plan.reason, detail=plan.detail)


IDENTITY = RunIdentity(commit="c0ffee" + "0" * 34, binary_sha256="b1" + "0" * 62, seat_label=None)
IMAGE = "routectl-capture:default"
CELL_TIMEOUT_S = 600


@functools.lru_cache(maxsize=None)
def planned_ids() -> FrozenSet[str]:
    return frozenset(s.id for s in matrix.expand(PATHS, matrix.load_rows(PATHS)))


def build_run(
    run_dir: str,
    plans: Sequence[CellPlan],
    inputs: Optional[ledger.RunInputs] = None,
    run_stop: Optional[RunStop] = None,
    identity: Optional[RunIdentity] = IDENTITY,
    token_budgets: Optional[Dict[str, int]] = None,
    cell_timeout_s: Optional[float] = CELL_TIMEOUT_S,
    only: Optional[Sequence[str]] = None,
) -> RunLedger:
    """run.json as run.py writes it, image and cell time limit included.
    `only` None records no glob for plans that hold every planned cell and
    each plan's id otherwise, as the `--only` run that kept them would;
    identity=None writes a null identity, image and cell_timeout_s, as
    `matrix.py expand` does; cell_timeout_s=None leaves only the limit null."""
    if only is None:
        ids = [p.cell_id for p in plans]
        only = () if planned_ids() <= set(ids) else ids
    led = RunLedger.new(inputs or matrix.run_inputs(PATHS), [p.spec() for p in plans]).with_only(only)
    if identity is not None:
        led = led.with_identity(identity).with_image(IMAGE)
        if cell_timeout_s is not None:
            led = led.with_cell_timeout(cell_timeout_s)
    if token_budgets:
        led = led.with_token_budgets(token_budgets)
    if run_stop is not None:
        led = led.with_run_stop(run_stop)
    for plan in plans:
        led = _advance(led, plan)
        cell_dir = os.path.join(run_dir, "cells", plan.cell_id)
        os.makedirs(cell_dir)
        has_evidence = plan.state is CellState.EXITED or plan.stopped_evidence
        if has_evidence and (plan.health is not None or plan.health_status != "ok" or plan.errors):
            write_evidence(cell_dir, plan)
        write_legs(cell_dir, plan)
        if plan.runner_log is not None:
            with open(cell_dir + ".runner.log", "w", encoding="utf-8") as handle:
                handle.write(plan.runner_log)
    ledger.write_atomic(os.path.join(run_dir, "run.json"), led)
    return led


def as_run_schema2(run_dir: str) -> None:
    """Rewrite run.json as the schema 2 writer left the same run: without
    the three inputs schema 3 added, the one difference test_ledger holds
    the recorded schema 2 sample to."""
    path = os.path.join(run_dir, "run.json")
    with open(path, encoding="ascii") as handle:
        doc = json.load(handle)
    doc["schema"] = ledger.SCHEMA_V2
    for name in ("only", "case_files", "lane_configs"):
        del doc["inputs"][name]
    with open(path, "w", encoding="ascii") as handle:
        handle.write(json.dumps(doc, indent=2, sort_keys=True) + "\n")


def planned(driver: str, lane: str, **kw: Any) -> List[CellPlan]:
    """One plan per cell the committed matrix expands for (driver, lane),
    in expansion order, with the spec's model, case and connection mode;
    `kw` sets the same evidence on each."""
    specs = matrix.expand(PATHS, matrix.load_rows(PATHS))
    return [
        CellPlan(driver=s.driver, ingress=s.expected_ingress, lane=s.lane, model=s.model, case=s.case,
                 connection_mode=s.connection_mode, **kw)
        for s in specs
        if s.driver == driver and s.lane == lane
    ]


def plant(name: str, **kw: Any) -> CellPlan:
    """A cell carrying one of the recorded planted-drop snapshots."""
    responses = name == "request-leg-plant"
    base = CellPlan(
        driver="codex.sh" if responses else "hermes-chat.sh",
        ingress="openai-responses" if responses else "openai",
        lane="openai-responses" if responses else "openai-compat.ollama",
        model=name,
        health=recorded(name),
    )
    return replace(base, **kw)


def response_leg_finding(data: dict) -> None:
    """Moves the recorded request-leg finding to the response leg."""
    finding = data["wire_check"]["loss_findings"][0]
    finding.update(leg="response", path="/output/0/status")


def edited_health(name: str, edit: "callable") -> str:  # type: ignore[valid-type]
    doc = recorded_doc(name)
    edit(doc["data"])
    return json.dumps(doc)


def as_schema(text: str, version: int) -> str:
    """This writer's cells.jsonl as an earlier writer left the same cells:
    request errors, unanswered sessions and budget checks unsaid, a learned
    verdict only as a marker, and an incomplete check as schema 2's key. test_cells_record
    holds both earlier layouts to files their writers wrote."""
    docs = [json.loads(line) for line in text.splitlines()]
    docs[0]["schema"] = f"routectl-wire-watch-cells/{version}"
    for doc in docs[1:] if version < 3 else ():
        markers = [m for m in doc["markers"] if not m.startswith(("request-error:", "no-request-answered", "check-"))]
        is_incomplete = "check-incomplete" in doc["markers"]
        doc["markers"] = markers + (["learned-negative"] if doc.pop("learned") else [])
        if version == 2:
            doc["check_incomplete"] = None if doc["driver_rc"] is None else is_incomplete
    return "".join(json.dumps(doc, ensure_ascii=True, sort_keys=True) + "\n" for doc in docs)


def read_jsonl(path: str) -> List[dict]:
    with open(path, encoding="ascii") as handle:
        return [json.loads(line) for line in handle]
