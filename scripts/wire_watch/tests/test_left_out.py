"""report.py: planned cells with no record in run.json, the files edited
since the baseline, and what an older run.json leaves the report unable to
say.

Every run goes through report_cells.build_run (the real ledger writer) over
the committed matrix, NOT_RUN where no evidence matters; the one run.py run
goes through test_run.Rig.
"""

from __future__ import annotations

import os
import sys
import unittest
from dataclasses import replace
from typing import List, Optional, Sequence

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import report_cells as rc  # noqa: E402
from report_cells import CellPlan  # noqa: E402
from test_report import GENERATED, full_matrix_plans  # noqa: E402
from test_report_baseline import NEXT, BaselineCase, section  # noqa: E402
from test_report_use import PaidRoot  # noqa: E402
from test_run import Rig  # noqa: E402

import decide_md  # noqa: E402
import left_out  # noqa: E402
import matrix  # noqa: E402
import mdtext  # noqa: E402
import report  # noqa: E402

NO_RECORD = "- planned cell with no record in `run.json`: "
GEMINI = "*.gemini-cloud-code.*"
FILE_LISTS = ("### Case files edited", "### Lane configs edited")
CASE_FILE, LANE_CONFIG = "plain-turn-01.json", "anthropic-api.front-proxy.toml"


def reasons(built: report.Built) -> List[str]:
    """The header's status reasons."""
    text = built.files[report.REPORT_MD]
    header = text[text.index("Status: "):text.index("Cells: ")]
    return [line for line in header.splitlines() if line.startswith("- ")]


def header(built: report.Built) -> List[str]:
    text = built.files[report.REPORT_MD]
    return text[:text.index("Status: ")].splitlines()


class LeftOutCase(BaselineCase):
    def built(self, plans: Sequence[CellPlan], only: Sequence[str] = (), schema2: bool = False,
              paths: matrix.Paths = rc.PATHS, kept: Optional[str] = None, **inputs: object) -> report.Built:
        run_dir = self.run_dir()
        recorded = replace(matrix.run_inputs(rc.PATHS), **inputs)  # type: ignore[arg-type]
        rc.build_run(run_dir, plans, inputs=recorded, identity=NEXT, only=only)
        if schema2:
            rc.as_run_schema2(run_dir)
        return report.build(run_dir, paths, report.context(paths, None), GENERATED, kept)


class MissingCellTests(LeftOutCase):
    def test_a_planned_cell_with_no_record_makes_the_run_incomplete_and_is_named(self) -> None:
        plans = full_matrix_plans()

        whole, short = self.built(plans), self.built(plans[:4] + plans[5:-1])

        self.assertEqual((whole.complete, reasons(whole)), (True, []))
        self.assertFalse(short.complete)
        self.assertEqual(reasons(short), [NO_RECORD + mdtext.esc(p.cell_id) for p in (plans[4], plans[-1])])

    def test_only_a_cell_its_globs_keep_is_missing_from_an_only_run(self) -> None:
        kept = [p for p in full_matrix_plans() if ".gemini-cloud-code." in p.cell_id]
        self.assertGreater(len(kept), 2)
        globs = ["no-such-cell", GEMINI]

        whole, short = self.built(kept, globs), self.built(kept[1:], globs)

        self.assertEqual((whole.complete, reasons(whole)), (True, []))
        self.assertFalse(short.complete)
        self.assertEqual(reasons(short), [NO_RECORD + mdtext.esc(kept[0].cell_id)])

    def test_a_run_json_with_no_cells_gives_that_one_reason(self) -> None:
        built = self.built([])

        self.assertEqual(reasons(built), ["- `run.json` holds no cells"])

    def test_the_globs_match_case_as_run_py_matches_them(self) -> None:
        plans = full_matrix_plans()

        built = self.built(plans[1:], [plans[0].cell_id.upper()])

        self.assertEqual(reasons(built), [])

    def test_another_table_on_disk_is_the_one_reason_given(self) -> None:
        plans = full_matrix_plans()
        for name in ("cells.tsv", "models.tsv"):
            with self.subTest(name):
                root = PaidRoot(self._tmp.name, "")
                with open(os.path.join(os.path.dirname(root.paths.cells_tsv), name), "a", encoding="utf-8") as handle:
                    handle.write("# edited after the run\n")

                built = self.built(plans[1:], paths=root.paths)

                self.assertFalse(built.complete)
                self.assertEqual(reasons(built),
                                 [f"- `run.json` was expanded from a different `{name}` than the one on disk"])

    def test_an_only_run_run_py_made_misses_nothing_until_a_record_is_gone(self) -> None:
        rig = Rig(self.run_dir())
        done = rig.run([GEMINI])
        self.assertEqual(done.returncode, 0, done.stderr)

        led = report.load_run(rig.report, rc.PATHS).led

        assert led is not None
        planned = matrix.expand(rc.PATHS, matrix.load_rows(rc.PATHS))
        self.assertLess(len(led.entries), len(planned))
        self.assertEqual(left_out.missing_cells(led, planned), ())
        self.assertEqual(left_out.missing_cells(replace(led, entries=led.entries[1:]), planned),
                         (led.entries[0].spec.id,))


class OlderRunJsonTests(LeftOutCase):
    def older_lines(self, built: report.Built) -> List[str]:
        return [line for line in header(built) if "does not record its `--only` globs" in line]

    def test_an_older_run_says_it_cannot_tell_and_stays_complete(self) -> None:
        plans = full_matrix_plans()

        now, older = self.built(plans), self.built(plans[1:], schema2=True)

        self.assertEqual(self.older_lines(now), [])
        self.assertEqual((older.complete, reasons(older)), (True, []))
        self.assertEqual(self.older_lines(older), [left_out.OLDER_RUN_LINE])

    def test_each_older_side_of_a_comparison_is_named_and_its_edits_are_not_known(self) -> None:
        plans = full_matrix_plans()
        edited = {field: {name: "0" * 64 for name in getattr(matrix.run_inputs(rc.PATHS), field)}
                  for field in ("case_files", "lane_configs")}
        rows = (
            ("baseline", True, False, [left_out.OLDER_BASELINE_LINE]),
            ("run", False, True, [left_out.OLDER_RUN_LINE]),
            ("both", True, True, [left_out.OLDER_RUN_LINE, left_out.OLDER_BASELINE_LINE]),
            ("neither", False, False, []),
        )
        for name, then, now, said in rows:
            with self.subTest(name):
                self.fresh()
                kept = self.kept(plans, schema2=then)

                built = self.built(plans, schema2=now, kept=kept, **edited)

                self.assertTrue(built.complete, reasons(built))
                self.assertEqual(self.older_lines(built), said)
                for heading in FILE_LISTS:
                    body = section(built.files[report.REPORT_MD], heading).split()
                    self.assertEqual(body == decide_md.NOT_KNOWN.split(), bool(said), heading)

    def test_a_cell_missing_beside_an_older_baseline_is_still_missing(self) -> None:
        plans = full_matrix_plans()

        built = self.built(plans[1:], kept=self.kept(plans, schema2=True))

        self.assertEqual(reasons(built), [NO_RECORD + mdtext.esc(plans[0].cell_id)])


class EditedFileTests(LeftOutCase):
    def test_an_edited_case_file_and_lane_config_are_named(self) -> None:
        plans = full_matrix_plans()
        kept = self.kept(plans)
        recorded = matrix.run_inputs(rc.PATHS)
        cases = {**recorded.case_files, CASE_FILE: "0" * 64}  # type: ignore[dict-item]
        configs = {**recorded.lane_configs, LANE_CONFIG: "0" * 64}  # type: ignore[dict-item]

        same = self.built(plans, kept=kept)
        edited = self.built(plans, kept=kept, case_files=cases, lane_configs=configs)

        def shown(built: report.Built) -> List[str]:
            return [section(built.files[report.REPORT_MD], heading).strip() for heading in FILE_LISTS]

        self.assertEqual(shown(same), ["- none", "- none"])
        self.assertEqual(shown(edited), [f"- `{CASE_FILE}`", f"- `{LANE_CONFIG}`"])
        self.assertTrue(edited.complete)


if __name__ == "__main__":
    unittest.main()
