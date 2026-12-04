"""run.py's binary gate: the hash check, the run-dir snapshot every cell
mounts, the identity flags and the seat label a cell is told.

Every run goes through test_run.Rig: a stub run_capture records the
ROUTECTL_BIN and seat label it was given and the sha256 of the bytes at
that ROUTECTL_BIN, and a stub routectl binary stands in for a release build.
"""

import os
import signal
import stat
import sys
import tempfile
import types
import unittest
from typing import List
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
WIRE_WATCH = os.path.dirname(HERE)
sys.path.insert(0, WIRE_WATCH)
sys.path.insert(0, HERE)

import binary_snapshot  # noqa: E402
import run  # noqa: E402
from ledger import RunIdentity  # noqa: E402
from test_run import RIG_COMMIT, SEAT_PAIRING, Rig, ids_matching, sha256_of  # noqa: E402

ANOTHER_BINARY = b"#!/bin/sh\n# a different build\nexit 0\n"


class GateTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.rig = Rig(self._tmp.name)

    def tearDown(self) -> None:
        self.rig.kill_leftovers()
        self._tmp.cleanup()

    def assert_nothing_written(self) -> None:
        for name in ("run.json", "cells", "routectl.bin"):
            self.assertFalse(os.path.lexists(os.path.join(self.rig.report, name)), name)
        self.assertEqual(self.rig.records("start"), {})


class HashGateTests(GateTestCase):
    def test_a_binary_whose_hash_differs_exits_5_and_starts_nothing(self) -> None:
        other = os.path.join(self.rig.root, "other-routectl")
        with open(other, "wb") as handle:
            handle.write(ANOTHER_BINARY)
        cell = ids_matching(SEAT_PAIRING)[0]

        done = self.rig.run(
            [cell], "--commit", RIG_COMMIT, "--binary-sha256", sha256_of(other), identity=False,
        )

        self.assertEqual(done.returncode, run.EXIT_BINARY, done.stderr)
        self.assert_nothing_written()

    def test_a_matching_binary_runs_and_the_cell_mounts_the_snapshot(self) -> None:
        cell = ids_matching(SEAT_PAIRING)[0]

        done = self.rig.run([cell])

        self.assertEqual(done.returncode, 0, done.stderr)
        record = self.rig.records("start")[cell]
        self.assertEqual(record["routectl_bin"], self.rig.snapshot)
        self.assertEqual(record["bin_sha256"], self.rig.binary_sha256)
        self.assertEqual(stat.S_IMODE(os.stat(self.rig.snapshot).st_mode), 0o500)

    def test_a_rebuild_during_the_run_does_not_reach_a_later_cell(self) -> None:
        cells = ids_matching(SEAT_PAIRING)[:2]
        self.rig.behave({cells[0]: {"overwrite": self.rig.binary}})

        done = self.rig.run(cells, "--concurrency", "1")

        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertNotEqual(sha256_of(self.rig.binary), self.rig.binary_sha256, "the source was never rebuilt")
        later = self.rig.records("start")[cells[1]]
        self.assertEqual(later["routectl_bin"], self.rig.snapshot)
        self.assertEqual(later["bin_sha256"], self.rig.binary_sha256)

    def test_run_json_carries_the_identity(self) -> None:
        cell = ids_matching(SEAT_PAIRING)[0]

        done = self.rig.run([cell], "--seat-label", "b.2")

        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(
            self.rig.ledger().identity,
            RunIdentity(commit=RIG_COMMIT, binary_sha256=self.rig.binary_sha256, seat_label="b.2"),
        )

    def test_a_report_dir_already_holding_a_snapshot_is_refused(self) -> None:
        os.mkdir(self.rig.report, 0o700)
        with open(self.rig.snapshot, "wb") as handle:
            handle.write(ANOTHER_BINARY)

        done = self.rig.run(ids_matching(SEAT_PAIRING)[:1])

        self.assertEqual(done.returncode, run.EXIT_REPORT_DIR, done.stderr)
        with open(self.rig.snapshot, "rb") as handle:
            self.assertEqual(handle.read(), ANOTHER_BINARY)
        self.assertFalse(os.path.lexists(os.path.join(self.rig.report, "run.json")))


class SeatLabelTests(GateTestCase):
    def test_every_cell_is_told_the_seat_label_only_when_one_is_given(self) -> None:
        cells = ids_matching(SEAT_PAIRING)[:2]
        for label in ("seat-b", None):
            with self.subTest(label=label):
                rig = Rig(tempfile.mkdtemp(dir=self._tmp.name))
                flags = ["--concurrency", "1"] + (["--seat-label", label] if label else [])

                done = rig.run(cells, *flags)

                self.assertEqual(done.returncode, 0, done.stderr)
                records = rig.records("start")
                self.assertEqual(sorted(records), sorted(cells))
                for record in records.values():
                    self.assertEqual(record["seat_label"], label)
                    self.assertEqual("ROUTECTL_CAPTURE_ANTHROPIC_SEAT_LABEL" in record["env"], label is not None)


class RefusalTests(GateTestCase):
    """One row per refusal; each leaves the report dir without a run."""

    def run_without_identity(self, *flags: str, extra_env=None):
        return self.rig.run(ids_matching(SEAT_PAIRING)[:1], *flags, identity=False, extra_env=extra_env)

    def test_identity_flags_outside_their_grammar_are_usage_errors(self) -> None:
        good_sha = self.rig.binary_sha256
        rows = [
            ("commit missing", ["--binary-sha256", good_sha], "--commit"),
            ("commit uppercase", ["--commit", RIG_COMMIT.upper(), "--binary-sha256", good_sha], "--commit"),
            ("commit short", ["--commit", RIG_COMMIT[:-1], "--binary-sha256", good_sha], "--commit"),
            ("sha missing", ["--commit", RIG_COMMIT], "--binary-sha256"),
            ("sha short", ["--commit", RIG_COMMIT, "--binary-sha256", good_sha[:-1]], "--binary-sha256"),
            ("sha not hex", ["--commit", RIG_COMMIT, "--binary-sha256", "g" * 64], "--binary-sha256"),
            ("seat label space",
             ["--commit", RIG_COMMIT, "--binary-sha256", good_sha, "--seat-label", "a b"], "--seat-label"),
            ("seat label slash",
             ["--commit", RIG_COMMIT, "--binary-sha256", good_sha, "--seat-label", "a/b"], "--seat-label"),
            ("seat label empty",
             ["--commit", RIG_COMMIT, "--binary-sha256", good_sha, "--seat-label", ""], "--seat-label"),
        ]
        for name, flags, named in rows:
            with self.subTest(name):
                done = self.run_without_identity(*flags)
                self.assertEqual(done.returncode, run.EXIT_USAGE, done.stderr)
                self.assertIn(named, done.stderr)
                self.assert_nothing_written()

    def test_a_binary_that_cannot_be_snapshot_exits_5(self) -> None:
        directory = os.path.join(self.rig.root, "a-directory")
        os.mkdir(directory)
        fifo = os.path.join(self.rig.root, "a-fifo")
        os.mkfifo(fifo)
        rows = [
            ("missing", os.path.join(self.rig.root, "absent"), "cannot be opened"),
            ("a directory", directory, "not a regular file"),
            ("a fifo", fifo, "not a regular file"),
        ]
        for name, path, why in rows:
            with self.subTest(name):
                done = self.rig.run(ids_matching(SEAT_PAIRING)[:1], extra_env={"ROUTECTL_BIN": path})
                self.assertEqual(done.returncode, run.EXIT_BINARY, done.stderr)
                self.assertIn(why, done.stderr)
                self.assert_nothing_written()

    def test_a_binary_over_the_size_cap_exits_5(self) -> None:
        cap = len(self.rig.binary_sha256) // 2
        argv = self.rig.argv(ids_matching(SEAT_PAIRING)[:1])[2:]
        saved = {sig: signal.getsignal(sig) for sig in run.EXIT_FOR_SIGNAL}
        for sig, handler in saved.items():
            self.addCleanup(signal.signal, sig, handler)

        with mock.patch.object(binary_snapshot, "MAX_BINARY_BYTES", cap), \
                mock.patch.dict(os.environ, self.rig.env()), \
                mock.patch.object(run.logging, "basicConfig"), \
                self.assertLogs("wire_watch.run", level="ERROR") as logs:
            code = run.main(argv)

        self.assertGreater(os.path.getsize(self.rig.binary), cap)
        self.assertEqual(code, run.EXIT_BINARY)
        self.assertTrue(any("over %d bytes" % cap in line for line in logs.output), logs.output)
        self.assert_nothing_written()


class SnapshotTests(unittest.TestCase):
    def test_a_binary_that_grows_past_the_cap_after_its_size_check_leaves_no_snapshot(self) -> None:
        real_fstat = os.fstat

        def reports_empty(fd):
            info = real_fstat(fd)
            return types.SimpleNamespace(st_mode=info.st_mode, st_size=0)

        with tempfile.TemporaryDirectory() as tmp:
            source = os.path.join(tmp, "routectl")
            with open(source, "wb") as handle:
                handle.write(ANOTHER_BINARY)
            report = os.path.join(tmp, "report")
            os.mkdir(report)

            with mock.patch.object(binary_snapshot, "MAX_BINARY_BYTES", 8), \
                    mock.patch.object(binary_snapshot.os, "fstat", reports_empty):
                with self.assertRaisesRegex(binary_snapshot.BinaryRefused, "over 8 bytes"):
                    binary_snapshot.snapshot(source, report, sha256_of(source))

            self.assertEqual(os.listdir(report), [])


class ResolveAndDigestTests(unittest.TestCase):
    def test_the_binary_resolves_as_run_capture_resolves_it(self) -> None:
        default = os.path.join("/repo", "target", "release", "routectl")
        rows = [({}, default), ({"ROUTECTL_BIN": ""}, default), ({"ROUTECTL_BIN": "/x/routectl"}, "/x/routectl")]
        for environ, expected in rows:
            with self.subTest(environ=environ):
                self.assertEqual(binary_snapshot.resolve(environ, "/repo"), expected)

    def test_digest_hashes_without_copying(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "routectl")
            with open(path, "wb") as handle:
                handle.write(ANOTHER_BINARY)
            before: List[str] = sorted(os.listdir(tmp))

            self.assertEqual(binary_snapshot.digest(path), sha256_of(path))
            self.assertEqual(sorted(os.listdir(tmp)), before)


if __name__ == "__main__":
    unittest.main()
