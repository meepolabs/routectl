"""baseline.py: loading a kept report dir and refusing an ineligible one.

Every kept dir is built here through the real writers: run.json through
ledger.RunLedger.to_json, cells.jsonl through cells_record.text. Cell ids
are the committed matrix's own (report_cells.planned walks matrix.expand),
so `--check` against the checkout finds them shared. A refusal row edits
that writer output; nothing is hand-typed JSON.
"""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
import sys
import tempfile
import unittest
from dataclasses import replace
from typing import Callable, List, Optional, Sequence, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import report_cells as rc  # noqa: E402

import baseline  # noqa: E402
import cells_record  # noqa: E402
import matrix  # noqa: E402
from baseline import BaselineRefused, Current  # noqa: E402
from cells_record import Header, Record  # noqa: E402
from ledger import CellSpec, CellState, Outcome, RunLedger, RunStop  # noqa: E402

SCRIPT = os.path.join(rc.WIRE_WATCH, "baseline.py")
STAMP = "20261012T180000Z"
DIR_NAME = "report-" + STAMP
FRONT_PROXY = "anthropic-api.front-proxy"


def planned_specs() -> List[CellSpec]:
    return [p.spec() for p in rc.planned("claude-code.sh", FRONT_PROXY)]


def unplanned_specs() -> List[CellSpec]:
    """Cells no matrix expansion of the checkout plans (a nickname models.tsv lacks)."""
    return [replace(s, id=s.id.replace(f".{s.model}.", ".gone-model."), model="gone-model")
            for s in planned_specs()]


def ledger_for(specs: Sequence[CellSpec]) -> RunLedger:
    led = RunLedger.new(matrix.run_inputs(rc.PATHS), specs).with_identity(rc.IDENTITY).with_image(rc.IMAGE)
    led = led.with_cell_timeout(rc.CELL_TIMEOUT_S)
    for spec in specs:
        led = led.transition(spec.id, CellState.RUNNING).transition(spec.id, CellState.EXITED, rc=0)
    return led


def pass_record(cell_id: str) -> Record:
    return Record(id=cell_id, outcome=Outcome.PASS, reason=None, driver_rc=0, findings=(), markers=())


class Kept:
    """One kept report dir: run.json, cells.jsonl and triage.md as the
    writers and the triage step leave them."""

    def __init__(self, base: str, led: RunLedger, complete: bool = True, partial: bool = False,
                 records: Optional[Sequence[Record]] = None, name: str = DIR_NAME) -> None:
        self.dir = os.path.join(tempfile.mkdtemp(prefix="store-", dir=base), name)
        os.makedirs(self.dir)
        self.run_json = led.to_json().encode("utf-8")
        recs = [pass_record(e.spec.id) for e in led.entries] if records is None else list(records)
        header = Header(complete=complete, partial=partial,
                        run_json_sha256=hashlib.sha256(self.run_json).hexdigest())
        self.write(baseline.RUN_JSON, self.run_json)
        self.write(baseline.CELLS_JSONL, cells_record.text(header, recs).encode("ascii"))
        self.write(baseline.TRIAGE_MD, b"every finding reviewed\n")

    def path(self, name: str) -> str:
        return os.path.join(self.dir, name)

    def write(self, name: str, data: bytes) -> None:
        with open(self.path(name), "wb") as handle:
            handle.write(data)

    def read(self, name: str) -> bytes:
        with open(self.path(name), "rb") as handle:
            return handle.read()

    def edit_header(self, **changes: object) -> None:
        lines = self.read(baseline.CELLS_JSONL).decode("ascii").split("\n")
        doc = json.loads(lines[0])
        doc.update(changes)
        lines[0] = json.dumps(doc, ensure_ascii=True, sort_keys=True)
        self.write(baseline.CELLS_JSONL, "\n".join(lines).encode("ascii"))

    def drop_last_record(self) -> None:
        lines = self.read(baseline.CELLS_JSONL).decode("ascii").splitlines(keepends=True)
        self.write(baseline.CELLS_JSONL, "".join(lines[:-1]).encode("ascii"))

    def current(self, ids: Sequence[str]) -> Current:
        return Current(run_json=self.run_json + b" ", ids=ids)


def eligible(base: str) -> Kept:
    return Kept(base, ledger_for(planned_specs()))


# --- refusal rows: (name, token, kept dir, current run or None) -----------

Row = Tuple[str, str, Callable[[str], Tuple[Kept, Optional[Current]]]]


def _no_cells_jsonl(base: str) -> Tuple[Kept, Optional[Current]]:
    kept = eligible(base)
    os.unlink(kept.path(baseline.CELLS_JSONL))
    return kept, None


def _no_run_json(base: str) -> Tuple[Kept, Optional[Current]]:
    kept = eligible(base)
    os.unlink(kept.path(baseline.RUN_JSON))
    return kept, None


def _not_a_report_dir(base: str) -> Tuple[Kept, Optional[Current]]:
    return Kept(base, ledger_for(planned_specs()), name="kept-run"), None


def _unknown_cells_schema(base: str) -> Tuple[Kept, Optional[Current]]:
    kept = eligible(base)
    kept.edit_header(schema="routectl-wire-watch-cells/9")
    return kept, None


def _null_identity(base: str) -> Tuple[Kept, Optional[Current]]:
    led = replace(ledger_for(planned_specs()), identity=None)
    return Kept(base, led), None


def _null_image(base: str) -> Tuple[Kept, Optional[Current]]:
    led = ledger_for(planned_specs())
    return Kept(base, replace(led, inputs=replace(led.inputs, image=None))), None


def _null_cell_timeout(base: str) -> Tuple[Kept, Optional[Current]]:
    led = ledger_for(planned_specs())
    return Kept(base, replace(led, cell_timeout_s=None)), None


def _run_json_not_the_copy(base: str) -> Tuple[Kept, Optional[Current]]:
    kept = eligible(base)
    kept.write(baseline.RUN_JSON, kept.run_json + b"\n")
    return kept, None


def _report_incomplete(base: str) -> Tuple[Kept, Optional[Current]]:
    return Kept(base, ledger_for(planned_specs()), complete=False), None


def _run_stop(base: str) -> Tuple[Kept, Optional[Current]]:
    return Kept(base, ledger_for(planned_specs()).with_run_stop(RunStop.SWEEP_FAILED)), None


def _timed_out_cell(base: str) -> Tuple[Kept, Optional[Current]]:
    led = ledger_for(planned_specs())
    recs = [pass_record(e.spec.id) for e in led.entries]
    recs[-1] = replace(recs[-1], outcome=Outcome.TIMEOUT, driver_rc=None)
    return Kept(base, led, records=recs), None


def _only_run(base: str) -> Tuple[Kept, Optional[Current]]:
    return Kept(base, ledger_for(planned_specs()), partial=True), None


def _record_missing(base: str) -> Tuple[Kept, Optional[Current]]:
    kept = eligible(base)
    kept.drop_last_record()
    return kept, None


def _no_triage(base: str) -> Tuple[Kept, Optional[Current]]:
    kept = eligible(base)
    os.unlink(kept.path(baseline.TRIAGE_MD))
    return kept, None


def _same_bytes(base: str) -> Tuple[Kept, Optional[Current]]:
    kept = eligible(base)
    return kept, Current(run_json=kept.run_json, ids=[s.id for s in planned_specs()])


def _no_shared_cells(base: str) -> Tuple[Kept, Optional[Current]]:
    kept = Kept(base, ledger_for(unplanned_specs()))
    return kept, kept.current([s.id for s in planned_specs()])


ROWS: List[Row] = [
    ("cells.jsonl absent", baseline.MISSING, _no_cells_jsonl),
    ("run.json absent", baseline.MISSING, _no_run_json),
    ("dir not named report-<stamp>", baseline.MISSING, _not_a_report_dir),
    ("cells.jsonl schema unknown", baseline.SCHEMA, _unknown_cells_schema),
    ("run.json identity null", baseline.SCHEMA, _null_identity),
    ("run.json image null", baseline.SCHEMA, _null_image),
    ("run.json cell_timeout_s null", baseline.SCHEMA, _null_cell_timeout),
    ("run.json is not the hashed copy", baseline.HASH, _run_json_not_the_copy),
    ("report INCOMPLETE", baseline.INCOMPLETE, _report_incomplete),
    ("run_stop recorded", baseline.INCOMPLETE, _run_stop),
    ("a TIMEOUT cell", baseline.INCOMPLETE, _timed_out_cell),
    ("an --only run", baseline.PARTIAL, _only_run),
    ("a run.json cell without a record", baseline.IDS, _record_missing),
    ("no triage.md", baseline.UNTRIAGED, _no_triage),
    ("the current run itself", baseline.SELF, _same_bytes),
    ("no cell shared with the current run", baseline.NO_SHARED_CELLS, _no_shared_cells),
]


class BaselineCase(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.base = self._tmp.name

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def refused_token(self, kept: Kept, current: Optional[Current] = None) -> Optional[str]:
        try:
            baseline.load(kept.dir, current)
        except BaselineRefused as refused:
            return refused.token
        return None


class RefusalTokenTests(BaselineCase):
    def test_refusal_tokens(self) -> None:
        for name, token, make in ROWS:
            with self.subTest(name):
                kept, current = make(self.base)

                self.assertEqual(self.refused_token(kept, current), token)

    def test_every_token_has_a_row(self) -> None:
        self.assertEqual({token for _, token, _ in ROWS}, set(baseline.TOKENS))

    def test_a_symlinked_report_dir_is_missing(self) -> None:
        kept = eligible(self.base)
        link = os.path.join(self.base, DIR_NAME)
        os.symlink(kept.dir, link)

        with self.assertRaises(BaselineRefused) as raised:
            baseline.load(link)

        self.assertEqual(raised.exception.token, baseline.MISSING)
        self.assertEqual(baseline.load(kept.dir).stamp, STAMP)


class TriagePresenceTests(BaselineCase):
    def test_triage_presence_only(self) -> None:
        def empty(kept: Kept) -> None:
            kept.write(baseline.TRIAGE_MD, b"")

        def symlink(kept: Kept) -> None:
            target = os.path.join(self.base, "triage-elsewhere.md")
            with open(target, "wb") as handle:
                handle.write(b"reviewed elsewhere\n")
            os.unlink(kept.path(baseline.TRIAGE_MD))
            os.symlink(target, kept.path(baseline.TRIAGE_MD))

        for name, edit in (("empty", empty), ("symlink", symlink)):
            with self.subTest(name):
                kept = eligible(self.base)
                edit(kept)

                self.assertEqual(self.refused_token(kept), baseline.UNTRIAGED)

    def test_a_non_empty_triage_md_is_never_parsed(self) -> None:
        kept = eligible(self.base)
        kept.write(baseline.TRIAGE_MD, b"\xff\x00 not text, not markdown {\n")

        self.assertIsNone(self.refused_token(kept))


class EarlierRunJsonTests(BaselineCase):
    """A kept dir whose run.json is testdata/run-schema2.json, or its
    schema 1 sibling."""

    def kept(self, sample: str, edit: Callable[[dict], None] = lambda doc: None) -> Kept:
        with open(os.path.join(rc.TESTDATA, sample), encoding="ascii") as handle:
            text = handle.read()
        ids = [c["id"] for c in json.loads(text)["cells"]]
        doc = json.loads(text)
        edit(doc)
        data = (text if doc == json.loads(text) else json.dumps(doc)).encode("ascii")
        kept = eligible(self.base)
        kept.run_json = data
        kept.write(baseline.RUN_JSON, data)
        header = Header(complete=True, partial=False, run_json_sha256=hashlib.sha256(data).hexdigest())
        kept.write(baseline.CELLS_JSONL, cells_record.text(header, [pass_record(i) for i in ids]).encode("ascii"))
        return kept

    def test_a_schema_2_run_json_is_accepted_and_says_nothing_of_the_later_inputs(self) -> None:
        kept = self.kept("run-schema2.json")

        loaded = baseline.load(kept.dir, kept.current([r["id"] for r in json.loads(kept.run_json)["cells"]]))

        self.assertEqual(loaded.ledger.schema_version, 2)
        self.assertIsNone(loaded.ledger.inputs.only)

    def test_a_schema_2_run_json_with_a_later_key_and_a_schema_1_one_are_refused(self) -> None:
        rows = [
            ("later key", "run-schema2.json", lambda doc: doc["inputs"].update(only=[]), "unexpected ['only']"),
            ("schema 1", "run-schema1.json", lambda doc: None, "schema 1 records no identity"),
        ]
        for name, sample, edit, why in rows:
            with self.subTest(name):
                with self.assertRaises(BaselineRefused) as raised:
                    baseline.load(self.kept(sample, edit).dir)

                self.assertEqual(raised.exception.token, baseline.SCHEMA)
                self.assertIn(why, raised.exception.detail)


class EligibleTests(BaselineCase):
    def test_eligible_loads(self) -> None:
        kept = eligible(self.base)
        led = ledger_for(planned_specs())
        ids = [s.id for s in planned_specs()]

        loaded = baseline.load(kept.dir, kept.current(ids))

        self.assertEqual(loaded.stamp, STAMP)
        self.assertEqual(loaded.commit, rc.IDENTITY.commit)
        self.assertEqual([r.id for r in loaded.records], ids)
        self.assertEqual(loaded.ledger, led)
        self.assertEqual(loaded.header, Header(True, False, hashlib.sha256(kept.run_json).hexdigest()))

    def test_a_trailing_slash_names_the_same_dir(self) -> None:
        kept = eligible(self.base)

        self.assertEqual(baseline.load(kept.dir + "/").stamp, STAMP)


class CheckCliTests(BaselineCase):
    def run_check(self, directory: str, root: str = rc.REPO) -> subprocess.CompletedProcess:
        return subprocess.run(
            [sys.executable, "-I", SCRIPT, "--check", directory, "--root", root],
            capture_output=True, text=True, timeout=60, env={"PATH": os.environ.get("PATH", "")},
        )

    def test_check_cli_agrees(self) -> None:
        for name, token, make in ROWS:
            if token == baseline.SELF:
                continue
            with self.subTest(name):
                kept, _ = make(self.base)

                done = self.run_check(kept.dir)

                self.assertEqual(done.returncode, baseline.EXIT_REFUSED, done.stdout + done.stderr)
                self.assertTrue(done.stdout.startswith(f"baseline refused: {token} ("), done.stdout)

    def test_check_accepts_an_eligible_dir_and_names_what_it_left(self) -> None:
        kept = eligible(self.base)

        done = self.run_check(kept.dir)

        self.assertEqual(done.returncode, baseline.EXIT_ACCEPTED, done.stdout + done.stderr)
        self.assertEqual(done.stdout.splitlines(), [
            f"baseline accepted: {STAMP} commit {rc.IDENTITY.commit}",
            f"not checked: {baseline.SELF} (report.py checks it against the run)",
        ])

    def test_check_refuses_when_the_planned_matrix_does_not_expand(self) -> None:
        kept = eligible(self.base)

        done = self.run_check(kept.dir, root=os.path.join(self.base, "no-checkout"))

        self.assertEqual(done.returncode, baseline.EXIT_REFUSED)
        self.assertEqual(done.stdout, "")
        self.assertIn("planned matrix unavailable", done.stderr)

    def test_check_requires_its_option(self) -> None:
        done = subprocess.run([sys.executable, "-I", SCRIPT, "--root", rc.REPO],
                              capture_output=True, text=True, timeout=60)

        self.assertEqual(done.returncode, baseline.EXIT_REFUSED)
        self.assertIn("--check is required", done.stderr)


if __name__ == "__main__":
    unittest.main()
