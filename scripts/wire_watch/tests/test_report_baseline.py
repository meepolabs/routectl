"""report.py --baseline: a run compared with a kept report dir.

Every run is built through report_cells (the real ledger writer and the
real per-cell evidence writer) over the committed matrix's full expansion,
so a published report is COMPLETE and not partial. A kept dir is exactly
what report.publish leaves plus the triage step's triage.md. The current
run records another commit, as a later release's run does, so its run.json
bytes differ from the baseline's.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from dataclasses import replace
from typing import Callable, Dict, List, Optional, Sequence, Tuple
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import report_cells as rc  # noqa: E402
from report_cells import CellPlan  # noqa: E402
from test_lane_verdict import FRONT_PROXY, front_proxy_passing  # noqa: E402
from test_report import GENERATED, full_matrix_plans  # noqa: E402
from test_report_use import table_rows  # noqa: E402

import baseline  # noqa: E402
import cells_record  # noqa: E402
import matrix  # noqa: E402
import mdtext  # noqa: E402
import report  # noqa: E402
from ledger import Outcome, RunIdentity, RunInputs, RunStop  # noqa: E402

SCRIPT = os.path.join(rc.WIRE_WATCH, "report.py")
SCRUB = os.path.join(rc.REPO, "scripts", "scrub-fixture.sh")
STAMP = "20261012T180000Z"
NEXT_COMMIT = "dec1de" + "0" * 34
NEXT = RunIdentity(commit=NEXT_COMMIT, binary_sha256="b2" + "0" * 62, seat_label=None)
FINDING = rc.recorded("request-leg-plant")
FP = mdtext.esc(FRONT_PROXY)


def front_proxy(**cells: Dict[str, object]) -> List[CellPlan]:
    """The 18 front-proxy cells passing, cell `i` changed by cells[f"c{i}"]."""
    plans = front_proxy_passing()
    return [replace(p, **cells.get(f"c{i}", {})) for i, p in enumerate(plans)]  # type: ignore[arg-type]


def full_run(changed: Sequence[CellPlan]) -> List[CellPlan]:
    """The full planned matrix: `changed` where its ids are, NOT_RUN elsewhere."""
    by_id = {p.cell_id: p for p in changed}
    return [by_id.get(p.cell_id, p) for p in full_matrix_plans()]


def section(text: str, heading: str) -> str:
    """The body under `heading` (## or ###) up to the next heading of any level."""
    lines = text.splitlines()
    start = lines.index(heading)
    body: List[str] = []
    for line in lines[start + 1:]:
        if line.startswith("#"):
            break
        body.append(line)
    return "\n".join(body)


def ids_in(body: str, plans: Sequence[CellPlan]) -> List[int]:
    """Indexes of the plans whose cell id the body names. One case id is a
    prefix of another (plain-turn-01, plain-turn-01-fp), so the id must end
    where a list line or table cell ends it."""
    return [i for i, p in enumerate(plans) if re.search(re.escape(mdtext.esc(p.cell_id)) + "[ :]", body)]


class BaselineCase(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.fresh()

    def fresh(self) -> None:
        """A new, empty store: one per subTest."""
        self.store = tempfile.mkdtemp(prefix="store-", dir=self._tmp.name)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def run_dir(self) -> str:
        return tempfile.mkdtemp(prefix="run-", dir=self._tmp.name)

    def kept(self, plans: Sequence[CellPlan], stamp: str = STAMP, triage: bool = True,
             schema2: bool = False, **kw: object) -> str:
        """Run 1 built, published into the store and triaged."""
        run_dir = self.run_dir()
        rc.build_run(run_dir, plans, **kw)  # type: ignore[arg-type]
        if schema2:
            rc.as_run_schema2(run_dir)
        built = report.build(run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED)
        final = report.publish(self.store, stamp, built.files, built.raw_texts)
        if triage:
            with open(os.path.join(final, baseline.TRIAGE_MD), "w", encoding="ascii") as handle:
                handle.write("every finding reviewed\n")
        return final

    def current(self, plans: Sequence[CellPlan], inputs: Optional[RunInputs] = None) -> str:
        run_dir = self.run_dir()
        rc.build_run(run_dir, plans, inputs=inputs, identity=NEXT)
        return run_dir

    def report_md(self, run_dir: str, kept: Optional[str]) -> str:
        built = report.build(run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED, kept)
        return built.files[report.REPORT_MD]

    def harness_verdict(self, text: str, lane: str) -> str:
        rows = [line for line in section(text, "## Tested harness x lane").splitlines()
                if line.startswith("| claude |") and f"| {mdtext.esc(lane)} |" in line]
        self.assertEqual(len(rows), 1, rows)
        return [c.strip() for c in rows[0].strip("|").split(" | ")][4]


class FixturePairTests(BaselineCase):
    def test_fixture_pair_changes(self) -> None:
        then = front_proxy(c3={"health": FINDING}, c4={"health": FINDING})
        now = front_proxy(c4={"health": FINDING}, c5={"health": FINDING}, c6={"driver_rc": 1})
        kept = self.kept(full_run(then))
        run_dir = self.current(full_run(now))

        with self.assertLogs(report.LOG, "INFO"), mock.patch("builtins.print"):
            done = report.main(["--report-dir", run_dir, "--baseline", kept])
        published = sorted(n for n in os.listdir(run_dir) if n.startswith(report.REPORT_PREFIX))
        with open(os.path.join(run_dir, published[0], report.REPORT_MD), encoding="ascii") as handle:
            text = handle.read()

        self.assertEqual(done, report.EXIT_COMPLETE)
        self.assertEqual(ids_in(section(text, "### Newly broken cells"), now), [5, 6])
        self.assertEqual(ids_in(section(text, "### Newly fixed cells"), now), [3])
        self.assertEqual(ids_in(section(text, "## New findings"), now), [5, 6])
        self.assertEqual(ids_in(section(text, "## Standing findings"), now), [4])
        self.assertLess(text.index("## Changes"), text.index("## Lane verdict"))
        self.assertNotIn("## Findings", text.splitlines())


class NoBaselineTests(BaselineCase):
    def test_no_baseline(self) -> None:
        now = front_proxy(c4={"health": FINDING})
        run_dir = self.current(full_run(now))

        text = self.report_md(run_dir, None)

        self.assertIn("Baseline: none (every finding not set apart is new)", text.splitlines())
        self.assertEqual(ids_in(section(text, "## New findings"), now), [4])
        self.assertEqual(section(text, "## Standing findings").strip().splitlines()[-1], "- none")
        self.assertEqual(table_rows(text, "Lane verdict")[FP], ["new-findings", "18 of 18", "PASS 17, FINDING 1", "1", "0", "0"])
        self.assertEqual(self.harness_verdict(text, FRONT_PROXY), "new-findings")
        self.assertIn("- not compared: no baseline", section(text, "### Newly fixed cells"))


class EarlierRunJsonBaselineTests(BaselineCase):
    def test_a_schema_3_run_is_compared_with_a_schema_2_baseline(self) -> None:
        with open(os.path.join(rc.TESTDATA, "run-schema2.json"), "rb") as handle:
            run_json = handle.read()
        ids = [c["id"] for c in json.loads(run_json)["cells"]]
        kept = os.path.join(self.store, report.REPORT_PREFIX + STAMP)
        os.mkdir(kept)
        header = cells_record.Header(complete=True, partial=False, run_json_sha256=hashlib.sha256(run_json).hexdigest())
        records = [cells_record.Record(id=i, outcome=Outcome.PASS, reason=None, driver_rc=0,
                                       findings=(), markers=()) for i in ids]
        for name, data in ((report.RUN_JSON, run_json), (baseline.TRIAGE_MD, b"reviewed\n"),
                           (report.CELLS_JSONL, cells_record.text(header, records).encode("ascii"))):
            with open(os.path.join(kept, name), "wb") as handle:
                handle.write(data)
        shared = replace(front_proxy()[0], driver="codex.sh", ingress="openai-responses", lane="openai-responses",
                         connection_mode="base-url", model="fixture-codex", case="plain-turn-01")
        self.assertIn(shared.cell_id, ids)

        text = self.report_md(self.current([shared]), kept)

        self.assertIn("Baseline: report-" + STAMP + " (commit 0123456789abcdef0123456789abcdef01234567)",
                      text.splitlines())
        self.assertNotIn("not compared: no baseline", text)


class StandingFindingTests(BaselineCase):
    def test_standing_findings_are_not_new_with_their_baseline_and_new_without(self) -> None:
        plans = front_proxy(c4={"health": FINDING})
        kept = self.kept(full_run(plans))
        run_dir = self.current(full_run(plans))

        compared = self.report_md(run_dir, kept)
        alone = self.report_md(run_dir, None)

        self.assertEqual(table_rows(compared, "Lane verdict")[FP], ["no-new-findings", "18 of 18", "PASS 17, FINDING 1",
                                                                 "0", "1", "0"])
        self.assertEqual(self.harness_verdict(compared, FRONT_PROXY), "no-new-findings")
        self.assertEqual(ids_in(section(compared, "## Standing findings"), plans), [4])
        self.assertEqual(ids_in(section(compared, "## New findings"), plans), [])
        self.assertEqual(table_rows(alone, "Lane verdict")[FP][0], "new-findings")

    def test_a_new_key_beside_a_standing_one_reads_new(self) -> None:
        then = front_proxy(c4={"health": FINDING})
        now = front_proxy(c4={"health": rc.edited_health("request-leg-plant", rc.response_leg_finding)})
        kept = self.kept(full_run(then))

        text = self.report_md(self.current(full_run(now)), kept)

        self.assertEqual(table_rows(text, "Lane verdict")[FP][0], "new-findings")
        self.assertEqual(self.harness_verdict(text, FRONT_PROXY), "new-findings")


def bumped_claude(inputs: RunInputs) -> RunInputs:
    assert inputs.harness is not None
    return replace(inputs, harness=replace(inputs.harness, claude=inputs.harness.claude + "1"))


def front_proxy_upstream(inputs: RunInputs) -> RunInputs:
    assert inputs.models is not None
    models = tuple(replace(m, upstream=m.upstream + "-next") if m.lane == FRONT_PROXY else m
                   for m in inputs.models)
    return replace(inputs, models=models)


class InputsChangeTests(BaselineCase):
    def compared(self, edit: Callable[[RunInputs], RunInputs]) -> Tuple[str, List[CellPlan], RunInputs]:
        plans = front_proxy(c4={"health": FINDING})
        kept = self.kept(full_run(plans))
        inputs = edit(matrix.run_inputs(rc.PATHS))
        return self.report_md(self.current(full_run(plans), inputs), kept), plans, inputs

    def test_pin_change_keeps_matching(self) -> None:
        text, plans, inputs = self.compared(bumped_claude)

        old = matrix.run_inputs(rc.PATHS).harness.claude  # type: ignore[union-attr]
        self.assertEqual(section(text, "### Harness versions changed").split("\n")[1],
                         f"- claude: `{old}` -> `{inputs.harness.claude}`")  # type: ignore[union-attr]
        self.assertEqual(ids_in(section(text, "## Standing findings"), plans), [4])
        self.assertEqual(ids_in(section(text, "### Newly broken cells"), plans), [])
        self.assertEqual(table_rows(text, "Lane verdict")[FP][0], "no-new-findings")

    def test_model_upstream_changed(self) -> None:
        text, plans, _ = self.compared(front_proxy_upstream)

        changed = section(text, "### Models changed")
        self.assertIn(f"{FP} {mdtext.esc('fixture-sonnet')}: upstream", changed)
        self.assertIn("a different model: its cells have no baseline", changed)
        self.assertEqual(ids_in(section(text, "## New findings"), plans), [4])
        self.assertEqual(ids_in(section(text, "## Standing findings"), plans), [])
        self.assertEqual(table_rows(text, "Lane verdict")[FP][0], "new-findings")


class HeaderTests(BaselineCase):
    def test_header_names_baseline_by_stamp(self) -> None:
        plans = front_proxy(c4={"health": FINDING})
        kept = self.kept(full_run(plans))
        run_dir = self.current(full_run(plans))

        done = subprocess.run([sys.executable, "-I", SCRIPT, "--report-dir", run_dir, "--baseline", kept],
                              capture_output=True, text=True, timeout=300, check=False)

        self.assertEqual(done.returncode, report.EXIT_COMPLETE, done.stderr)
        published = done.stdout.strip()
        with open(os.path.join(published, report.REPORT_MD), encoding="ascii") as handle:
            text = handle.read()
        header = text[:text.index("## ")]
        self.assertIn(f"Baseline: report-{STAMP} (commit {rc.IDENTITY.commit})", header.splitlines())
        self.assertIn(STAMP, kept)
        self.assertNotIn(kept, text)
        self.assertIsNone(re.search(r"(^|[\s(])/[A-Za-z]", header, re.MULTILINE), header)
        scrub = subprocess.run(["bash", SCRUB, "--check", published], capture_output=True, timeout=120, check=False)
        self.assertEqual(scrub.returncode, 0)


# --- refusals: (token, make kept dir, make current run dir) ----------------

def _edit(path: str, change: Callable[[bytes], bytes]) -> None:
    with open(path, "rb") as handle:
        data = handle.read()
    with open(path, "wb") as handle:
        handle.write(change(data))


class RefusalTests(BaselineCase):
    def eligible(self) -> str:
        return self.kept(full_run(front_proxy()))

    def plain_current(self) -> str:
        return self.current(full_run(front_proxy(c1={"health": FINDING})))

    def k_missing(self) -> Tuple[str, str]:
        kept = self.eligible()
        os.unlink(os.path.join(kept, report.CELLS_JSONL))
        return kept, self.plain_current()

    def k_schema(self) -> Tuple[str, str]:
        kept = self.eligible()
        _edit(os.path.join(kept, report.CELLS_JSONL),
              lambda b: b.replace(cells_record.SCHEMA.encode(), cells_record.SCHEMA[:-1].encode() + b"9", 1))
        return kept, self.plain_current()

    def k_hash(self) -> Tuple[str, str]:
        kept = self.eligible()
        _edit(os.path.join(kept, report.RUN_JSON), lambda b: b + b"\n")
        return kept, self.plain_current()

    def k_incomplete(self) -> Tuple[str, str]:
        return self.kept(full_run(front_proxy()), run_stop=RunStop.RUN_SIZE), self.plain_current()

    def k_partial(self) -> Tuple[str, str]:
        return self.kept(front_proxy()), self.plain_current()

    def k_ids(self) -> Tuple[str, str]:
        kept = self.eligible()
        _edit(os.path.join(kept, report.CELLS_JSONL), lambda b: b"".join(b.splitlines(keepends=True)[:-1]))
        return kept, self.plain_current()

    def k_untriaged(self) -> Tuple[str, str]:
        return self.kept(full_run(front_proxy()), triage=False), self.plain_current()

    def k_self(self) -> Tuple[str, str]:
        run_dir = self.plain_current()
        built = report.build(run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED)
        kept = report.publish(self.store, STAMP, built.files, built.raw_texts)
        with open(os.path.join(kept, baseline.TRIAGE_MD), "w", encoding="ascii") as handle:
            handle.write("reviewed\n")
        return kept, run_dir

    def k_no_shared(self) -> Tuple[str, str]:
        kept = self.eligible()
        stranger = replace(front_proxy()[0], model="gone-model")
        return kept, self.current([stranger])

    ROWS = [
        (baseline.MISSING, k_missing),
        (baseline.SCHEMA, k_schema),
        (baseline.HASH, k_hash),
        (baseline.INCOMPLETE, k_incomplete),
        (baseline.PARTIAL, k_partial),
        (baseline.IDS, k_ids),
        (baseline.UNTRIAGED, k_untriaged),
        (baseline.SELF, k_self),
        (baseline.NO_SHARED_CELLS, k_no_shared),
    ]

    def test_every_token_has_a_row(self) -> None:
        self.assertEqual([token for token, _ in self.ROWS], list(baseline.TOKENS))

    def test_refused_baseline_publishes_nothing(self) -> None:
        for token, make in self.ROWS:
            with self.subTest(token):
                self.fresh()
                kept, run_dir = make(self)
                before = sorted(os.listdir(run_dir))

                done = subprocess.run([sys.executable, "-I", SCRIPT, "--report-dir", run_dir, "--baseline", kept],
                                      capture_output=True, text=True, timeout=300, check=False)

                self.assertEqual(done.returncode, report.EXIT_USAGE, done.stderr)
                self.assertEqual(sorted(os.listdir(run_dir)), before)
                self.assertIn(f"event=baseline-refused reason={token}\n", done.stderr)
                self.assertEqual(done.stdout, "")

    def test_a_finding_transplanted_onto_a_pass_record_is_refused_not_compared(self) -> None:
        then = front_proxy(c4={"health": FINDING})
        now = front_proxy(c5={"health": FINDING})
        kept = self.kept(full_run(then))
        path = os.path.join(kept, report.CELLS_JSONL)
        with open(path, encoding="ascii") as handle:
            lines = handle.read().splitlines(keepends=True)
        docs = [json.loads(line) for line in lines[1:]]
        source = next(d for d in docs if d["id"] == then[4].cell_id)
        target = next(i for i, d in enumerate(docs, 1) if d["id"] == then[5].cell_id)
        doc = dict(json.loads(lines[target]), findings=source["findings"])
        self.assertEqual((doc["outcome"], bool(doc["findings"])), ("PASS", True))
        lines[target] = json.dumps(doc, ensure_ascii=True, sort_keys=True) + "\n"
        with open(path, "w", encoding="ascii") as handle:
            handle.write("".join(lines))
        run_dir = self.current(full_run(now))
        before = sorted(os.listdir(run_dir))

        done = subprocess.run([sys.executable, "-I", SCRIPT, "--report-dir", run_dir, "--baseline", kept],
                              capture_output=True, text=True, timeout=300, check=False)

        self.assertEqual(done.returncode, report.EXIT_USAGE, done.stderr)
        self.assertIn(f"event=baseline-refused reason={baseline.SCHEMA}\n", done.stderr)
        with self.assertRaisesRegex(baseline.BaselineRefused,
                                    "PASS record carries findings, markers or learned verdicts"):
            baseline.load(kept)
        self.assertEqual(done.stdout, "")
        self.assertEqual(sorted(os.listdir(run_dir)), before)

    def run_refused(self, kept: str, run_dir: str) -> subprocess.CompletedProcess:
        """report.py --baseline over `run_dir`, asserting exit 2, empty
        stdout and the run dir listing unchanged."""
        before = sorted(os.listdir(run_dir))
        done = subprocess.run([sys.executable, "-I", SCRIPT, "--report-dir", run_dir, "--baseline", kept],
                              capture_output=True, text=True, timeout=300, check=False)
        self.assertEqual(done.returncode, report.EXIT_USAGE, done.stderr)
        self.assertEqual(done.stdout, "")
        self.assertEqual(sorted(os.listdir(run_dir)), before)
        return done

    def test_a_refused_baseline_file_is_not_quoted_in_the_log(self) -> None:
        planted = "unlisted-member-name"

        def in_run_json(data: bytes) -> bytes:
            return json.dumps({**json.loads(data), planted: 1}).encode("ascii")

        def in_cells(data: bytes) -> bytes:
            head, _, rest = data.partition(b"\n")
            return json.dumps({**json.loads(head), planted: 1}).encode("ascii") + b"\n" + rest

        for name, edit in ((report.RUN_JSON, in_run_json), (report.CELLS_JSONL, in_cells)):
            with self.subTest(name):
                self.fresh()
                kept, run_dir = self.eligible(), self.plain_current()
                _edit(os.path.join(kept, name), edit)
                with self.assertRaisesRegex(baseline.BaselineRefused, planted):
                    baseline.load(kept)

                done = self.run_refused(kept, run_dir)

                self.assertIn(f"event=baseline-refused reason={baseline.SCHEMA}\n", done.stderr)
                self.assertNotIn(planted, done.stderr)

    def test_inputs_compare_cannot_read_are_refused_after_the_baseline_is_accepted(self) -> None:
        inputs = matrix.run_inputs(rc.PATHS)
        assert inputs.models is not None
        extra = next(m for m in inputs.models if m.tier == "extra")
        doubled = replace(inputs, models=inputs.models + (extra,))
        kept = self.eligible()
        run_dir = self.current(full_run(front_proxy(c1={"health": FINDING})), doubled)

        done = self.run_refused(kept, run_dir)

        self.assertIn("event=compare-refused reason=current-model-twice\n", done.stderr)
        self.assertNotIn(extra.nickname, done.stderr)
        self.assertNotIn("event=baseline-refused", done.stderr)

    def test_an_unreadable_current_run_shares_no_cell_with_an_eligible_baseline(self) -> None:
        def not_ascii(path: str) -> None:
            _edit(path, lambda b: b + "\u00e9".encode("utf-8"))

        def malformed(path: str) -> None:
            _edit(path, lambda b: b[:len(b) // 2])

        for name, spoil in (("not ascii", not_ascii), ("malformed json", malformed)):
            with self.subTest(name):
                self.fresh()
                kept, run_dir = self.eligible(), self.plain_current()
                spoil(os.path.join(run_dir, report.RUN_JSON))

                done = self.run_refused(kept, run_dir)

                self.assertIn(f"event=baseline-refused reason={baseline.NO_SHARED_CELLS}\n", done.stderr)

    def test_an_eligible_baseline_publishes(self) -> None:
        kept, run_dir = self.eligible(), self.plain_current()
        before = set(os.listdir(run_dir))

        done = subprocess.run([sys.executable, "-I", SCRIPT, "--report-dir", run_dir, "--baseline", kept],
                              capture_output=True, text=True, timeout=300, check=False)

        self.assertEqual(done.returncode, report.EXIT_COMPLETE, done.stderr)
        self.assertEqual([n for n in set(os.listdir(run_dir)) - before if n.startswith(report.REPORT_PREFIX)],
                         [os.path.basename(done.stdout.strip())])


if __name__ == "__main__":
    unittest.main()
