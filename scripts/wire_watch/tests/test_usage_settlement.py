"""A cell's usage snapshot against the request rows its trace names.

The count, the post-stop verdict and the settle wait are all driven through
the real writer (scripts/drivers/lib/cell_evidence.py). The recorded trace
lines in testdata/request-finished.trace.log were copied from a release
binary's stderr, styling included; the hand-built lines here are checked
against them.
"""

import http.server
import json
import os
import subprocess
import sys
import tempfile
import threading
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
WIRE_WATCH = os.path.dirname(HERE)
REPO = os.path.abspath(os.path.join(WIRE_WATCH, "..", ".."))
WRITER = os.path.join(REPO, "scripts", "drivers", "lib", "cell_evidence.py")
RECORDED = os.path.join(WIRE_WATCH, "testdata", "request-finished.trace.log")
sys.path.insert(0, WIRE_WATCH)
sys.path.insert(0, os.path.dirname(WRITER))

import cell_evidence  # noqa: E402
import evidence  # noqa: E402
import run  # noqa: E402
import test_evidence  # noqa: E402
from evidence import CellEvidence, IncompleteReason  # noqa: E402
from test_evidence import request_finished, styled  # noqa: E402


def recorded_lines() -> list[str]:
    with open(RECORDED, encoding="utf-8") as handle:
        return handle.read().splitlines(keepends=True)


def traced_count(root: str, text: str) -> int:
    path = os.path.join(root, "count.trace.log")
    with open(path, "w", encoding="utf-8") as handle:
        handle.write(text)
    out = subprocess.run(
        [sys.executable, "-I", WRITER, "extract-lines", "requests", path],
        check=True, capture_output=True, text=True,
    )
    return int(out.stdout)


class CountTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = self._tmp.name

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_the_recorded_lines_carry_the_shape_the_fixtures_replicate(self) -> None:
        lines = recorded_lines()
        self.assertEqual(len(lines), 2)
        for line in lines:
            self.assertIn(styled(cell_evidence.REQUEST_FINISHED_TARGET) + " request finished request_id=", line)
            self.assertIn(" operation=inference ", line)
        hand = request_finished("x")
        self.assertIn(styled(cell_evidence.REQUEST_FINISHED_TARGET) + " request finished request_id=", hand)

    def test_the_count_is_exact_over_every_line_shape(self) -> None:
        forged_body = (
            "2026-08-25T10:00:00.100000Z TRACE request{}: " + styled("routectl_core::log_safe")
            + ' ingress request body ingress="openai" body={"content":"'
            + "routectl_cli::handlers::request_finished_log: request finished request_id=\\\"z\\\" operation=inference"
            + '"} redact_prompts_enabled=false\n'
        )
        forged_span = (
            "2026-08-25T10:00:00.200000Z  INFO request{alias=routectl_cli::handlers::request_finished_log: "
            "request finished operation=inference}: " + styled("routectl_cli::server") + " request finished\n"
        )
        unstyled = (
            "2026-08-25T10:00:00.300000Z  INFO routectl_cli::handlers::request_finished_log: "
            'request finished request_id="u" operation=inference\n'
        )
        quoted_id_tricks = request_finished('a\\" operation=count_tokens x=\\"')
        rows = [
            ("two recorded lines, the second a client-chosen id", "".join(recorded_lines()), 2),
            ("a probe row counts", request_finished("p", probe=True), 1),
            ("a count_tokens row does not", request_finished("c", operation="count_tokens"), 0),
            ("a repeated request id counts each line", request_finished("dup") * 2, 2),
            ("a body quoting the line raw does not", forged_body, 0),
            ("a span spelling the target before another target does not", forged_span, 0),
            ("an unstyled line does not", unstyled, 0),
            ("an id quoting operation=count_tokens is still inference", quoted_id_tricks, 1),
        ]
        for name, text, want in rows:
            with self.subTest(name):
                self.assertEqual(traced_count(os.path.join(self.root), text), want)
        mixed = "".join(text for _, text, _ in rows)
        self.assertEqual(traced_count(self.root, mixed), sum(want for _, _, want in rows))


def usage_with(requests: int, complete: bool = True) -> dict:
    body = test_evidence.usage_body()
    body["data"]["totals"].update({"requests": requests, "reasoning_tokens": 0, "cache_read_billed": 0})
    body["data"]["observation"]["complete"] = complete
    return body


class FinalizeVerdictTests(unittest.TestCase):
    """finalize names usage.json missing unless the ledger's request total
    equals the complete trace's count and the window's observation is
    complete; the reader then reads the cell as incomplete, and run.py as a
    cell without usage. The lane stop that follows is pinned by
    test_budget.BudgetRunTests.test_a_paid_cell_without_usage_stops_its_lane."""

    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = self._tmp.name

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def cell(self, name: str, lines: int, usage: dict, extra: tuple = (), trace: str = "") -> test_evidence.Cell:
        base = test_evidence.TRACE.replace(request_finished("r-1") + request_finished("r-2"), "")
        base += trace + "".join(request_finished(f"r-{i}") for i in range(lines))
        return test_evidence.make_cell(os.path.join(self.root, name), trace=base, usage=usage, extra=extra)

    def missing(self, cell: test_evidence.Cell) -> dict:
        return json.loads(cell.read("client_result.json"))["missing"]

    def test_three_traced_rows_against_two_in_the_ledger_is_unknown_use(self) -> None:
        cell = self.cell("short", 3, usage_with(2))

        self.assertEqual(self.missing(cell), {"usage.json": "unsettled 3/2"})
        result = evidence.read_cell(cell.out)
        self.assertEqual((result.reason, result.artifact), (IncompleteReason.ARTIFACT_MISSING, "usage.json"))
        self.assertIsNone(run.cell_tokens(cell.out))

    def test_more_rows_in_the_ledger_than_traced_is_unknown_use(self) -> None:
        cell = self.cell("over", 2, usage_with(3))

        self.assertEqual(self.missing(cell), {"usage.json": "unsettled 2/3"})
        self.assertIsNone(run.cell_tokens(cell.out))

    def test_equal_counts_read_the_cells_tokens(self) -> None:
        cell = self.cell("equal", 3, usage_with(3))

        self.assertEqual(self.missing(cell), {})
        self.assertIsInstance(evidence.read_cell(cell.out), CellEvidence)
        tokens = run.cell_tokens(cell.out)
        assert tokens is not None
        self.assertEqual((tokens.requests, tokens.input_tokens), (3, 17))

    def test_an_incomplete_observation_with_equal_counts_is_unknown_use(self) -> None:
        cell = self.cell("incomplete", 3, usage_with(3, complete=False))

        self.assertEqual(self.missing(cell), {"usage.json": "usage incomplete"})
        self.assertIsNone(run.cell_tokens(cell.out))

    def test_a_usage_body_without_a_request_total_is_unknown_use(self) -> None:
        body = usage_with(3)
        del body["data"]["totals"]["requests"]
        cell = self.cell("no-total", 3, body)

        self.assertEqual(self.missing(cell), {"usage.json": "usage unreadable: no request total"})

    def test_a_stop_other_than_clean_is_unknown_use_even_when_the_counts_agree(self) -> None:
        for stop in ("daemon killed after the stop grace", "daemon exited 3", ""):
            with self.subTest(stop or "empty"):
                cell = self.cell(f"stop-{len(stop)}", 3, usage_with(3), extra=("--daemon-stop", stop))

                self.assertEqual(self.missing(cell), {"usage.json": stop or "daemon stop unknown"})
                self.assertIsNone(run.cell_tokens(cell.out))

    def test_a_stop_not_stated_is_unknown_use(self) -> None:
        cell = test_evidence.Cell(os.path.join(self.root, "unstated"))
        os.makedirs(cell.dir)
        cell.write("health.json", json.dumps(test_evidence.health_body()))
        cell.write("usage.json", json.dumps(test_evidence.usage_body()))
        trace = os.path.join(self.root, "unstated.trace.log")
        with open(trace, "w", encoding="utf-8") as handle:
            handle.write(test_evidence.TRACE)
        argv = test_evidence.finalize_argv(cell.dir, trace)
        del argv[argv.index("--daemon-stop"):argv.index("--daemon-stop") + 2]
        subprocess.run(argv + ["--snapshot", "health=ok", "--snapshot", "usage=ok"], check=True, capture_output=True)

        self.assertEqual(self.missing(cell), {"usage.json": "daemon stop unknown"})

    def test_a_clean_stop_with_agreeing_counts_reads_the_cells_tokens(self) -> None:
        cell = self.cell("clean", 3, usage_with(3))

        self.assertEqual(self.missing(cell), {})
        self.assertIsNotNone(run.cell_tokens(cell.out))

    def test_a_truncated_trace_names_usage_json_missing_too(self) -> None:
        tokens = "".join(test_evidence.TRACE.splitlines(keepends=True)[0].replace('"anthropic"', f'"k{i}"')
                         for i in range(cell_evidence.INGRESS_MAX_TOKENS + 1))
        cell = self.cell("truncated", 3, usage_with(3), trace=tokens)

        result = json.loads(cell.read("client_result.json"))
        self.assertEqual(result["truncated"], ["ingress_kinds.txt"])
        self.assertEqual(result["missing"], {"usage.json": "trace artifacts truncated"})

    def test_a_live_trace_names_usage_json_missing_too(self) -> None:
        cell = self.cell("live", 3, usage_with(3), extra=("--trace-live", "--daemon-stop", "daemon survived SIGKILL"))

        self.assertEqual(self.missing(cell)["usage.json"], "daemon survived SIGKILL")

    def test_an_unreadable_trace_names_usage_json_missing_too(self) -> None:
        cell = test_evidence.Cell(os.path.join(self.root, "unread"))
        os.makedirs(cell.dir)
        cell.write("health.json", json.dumps(test_evidence.health_body()))
        cell.write("usage.json", json.dumps(usage_with(0)))
        subprocess.run(
            test_evidence.finalize_argv(cell.dir, os.path.join(self.root, "absent-trace"))
            + ["--snapshot", "health=ok", "--snapshot", "usage=ok"],
            check=True, capture_output=True,
        )

        self.assertEqual(self.missing(cell)["usage.json"], "trace not read")

    def test_every_verdict_fits_the_status_cap(self) -> None:
        big = cell_evidence.COUNT_MAX
        for reason in (f"unsettled {big}/{big}", "usage incomplete", "usage unreadable: no request total",
                       "usage unreadable: oversize", "usage unreadable: " + "IsADirectoryError",
                       "daemon killed after the stop grace", "daemon survived SIGKILL", "daemon exited 255",
                       "daemon stop unknown", "trace not read", "trace artifacts truncated"):
            with self.subTest(reason):
                self.assertLessEqual(len(json.dumps(reason)), cell_evidence.STATUS_MAX_JSON_BYTES)


class LaggingLedger:
    """/status/usage on loopback whose request total reads `before` for the
    first `lag` GETs, then `after`."""

    def __init__(self, before: int, after: int, lag: int) -> None:
        ledger = self
        self.gets = 0

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self) -> None:
                if self.path != cell_evidence.USAGE_PATH:
                    self.send_response(404)
                    self.send_header("content-length", "0")
                    self.end_headers()
                    return
                ledger.gets += 1
                count = before if ledger.gets <= lag else after
                body = json.dumps(usage_with(count)).encode()
                self.send_response(200)
                self.send_header("content-length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args: object) -> None:
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()


class SettleTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.trace = os.path.join(self._tmp.name, "trace.log")
        with open(self.trace, "w", encoding="utf-8") as handle:
            handle.write(request_finished("a") + request_finished("b") + request_finished("c"))

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def settle(self, url: str, cap: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, "-I", WRITER, "settle", "--trace", self.trace, "--url", url, "--cap-seconds", cap],
            capture_output=True, text=True, timeout=60,
        )

    def test_a_ledger_short_for_several_polls_then_caught_up_settles(self) -> None:
        ledger = LaggingLedger(before=2, after=3, lag=4)
        try:
            proc = self.settle(ledger.url, "5")
        finally:
            ledger.close()

        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(proc.stderr, "")
        self.assertEqual(ledger.gets, 5)

    def test_a_ledger_that_never_catches_up_returns_within_the_cap(self) -> None:
        ledger = LaggingLedger(before=2, after=2, lag=0)
        started = time.monotonic()
        try:
            proc = self.settle(ledger.url, "1")
        finally:
            ledger.close()
        elapsed = time.monotonic() - started

        self.assertEqual(proc.returncode, 1)
        self.assertEqual(proc.stderr.splitlines(), ["cell_evidence: usage not settled within 1s: traced 3, ledger 2"])
        self.assertLess(elapsed, 1 + 1.5)
        self.assertGreater(ledger.gets, 5, "it polled rather than giving up at once")

    def test_a_ledger_past_the_trace_never_settles(self) -> None:
        ledger = LaggingLedger(before=4, after=4, lag=0)
        try:
            proc = self.settle(ledger.url, "0.3")
        finally:
            ledger.close()

        self.assertEqual(proc.returncode, 1)

    def test_settle_writes_nothing(self) -> None:
        ledger = LaggingLedger(before=3, after=3, lag=0)
        before = sorted(os.listdir(self._tmp.name))
        try:
            proc = self.settle(ledger.url, "2")
        finally:
            ledger.close()

        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(sorted(os.listdir(self._tmp.name)), before)

    def test_bad_arguments_are_usage_errors(self) -> None:
        rows = [
            ("zero cap", ["--trace", self.trace, "--url", "http://127.0.0.1:1", "--cap-seconds", "0"]),
            ("cap not a number", ["--trace", self.trace, "--url", "http://127.0.0.1:1", "--cap-seconds", "x"]),
            ("not http", ["--trace", self.trace, "--url", "https://127.0.0.1:1", "--cap-seconds", "1"]),
            ("a path on the base", ["--trace", self.trace, "--url", "http://127.0.0.1:1/x", "--cap-seconds", "1"]),
            ("a flag missing", ["--trace", self.trace, "--cap-seconds", "1"]),
        ]
        for name, argv in rows:
            with self.subTest(name):
                proc = subprocess.run([sys.executable, "-I", WRITER, "settle", *argv], capture_output=True, text=True)
                self.assertEqual(proc.returncode, 2, proc.stderr)


if __name__ == "__main__":
    unittest.main()
