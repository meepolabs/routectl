"""kept_trace.py, run as capture_driver.sh runs it: what is kept of a stopped
run's trace, and when it is dropped. Every credential here is made up."""

from __future__ import annotations

import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
from typing import Dict, Optional

HERE = os.path.dirname(os.path.abspath(__file__))
WIRE_WATCH = os.path.dirname(HERE)
REPO = os.path.abspath(os.path.join(WIRE_WATCH, "..", ".."))
KEEPER = os.path.join(REPO, "scripts", "drivers", "lib", "kept_trace.py")
sys.path.insert(0, WIRE_WATCH)
sys.path.insert(0, os.path.join(REPO, "scripts", "container"))

import aws_profile  # noqa: E402
import scratch_size  # noqa: E402  (puts drivers/lib on the path)

import kept_trace  # noqa: E402

KEY = 'made/up "value"+0123'
HELD = {"ROUTECTL_DRIVER_OLLAMA_API_KEY": KEY}
AWS = {"Version": 1, "AccessKeyId": "MADEUPACCESS", "SecretAccessKey": "made/up/secret", "SessionToken": "madeuptoken"}


class KeptTraceTests(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = tmp.name
        self.out = os.path.join(self.root, ".cell-evidence")
        os.mkdir(self.out)
        self.kept = os.path.join(self.out, kept_trace.KEPT_NAME)

    def keep(self, trace: bytes, env: Optional[Dict[str, str]] = None, aws_config: str = "",
             ) -> "subprocess.CompletedProcess[bytes]":
        path = os.path.join(self.root, "trace.log")
        with open(path, "wb") as handle:
            handle.write(trace)
        return subprocess.run(
            [sys.executable, KEEPER, "--dir", self.out, "--trace", path, "--aws-config", aws_config],
            env={"PATH": os.environ.get("PATH", ""), **(env or {})}, capture_output=True, check=False)

    def read(self) -> bytes:
        with open(self.kept, "rb") as handle:
            return handle.read()

    def aws_config(self, credential: Optional[str]) -> str:
        path = os.path.join(self.root, "credential")
        if credential is not None:
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(credential)
        config = os.path.join(self.root, "config")
        with open(config, "w", encoding="utf-8") as handle:
            handle.write(aws_profile.render("routectl-cell", path, "us-east-1"))
        return config

    def test_a_short_trace_is_kept_whole_and_owner_only(self) -> None:
        for name, trace in (("text", b"one\ntwo\n"), ("empty", b""), ("not utf-8", b"\xff\xfe\n")):
            with self.subTest(name):
                done = self.keep(trace, HELD)

                self.assertEqual((done.returncode, self.read()), (0, trace), done.stderr)
                self.assertEqual(stat.S_IMODE(os.stat(self.kept).st_mode), 0o600)

    def test_a_long_trace_keeps_its_end_from_a_line_start(self) -> None:
        line = b"%09d\n"
        total = kept_trace.KEPT_MAX_BYTES // 10 + 1000
        trace = b"".join(line % n for n in range(total))

        self.keep(trace)

        head, _, kept = self.read().partition(b"\n")
        self.assertEqual(head, b"[%d earlier bytes left out]" % (len(trace) - len(kept)))
        self.assertTrue(trace.endswith(kept))
        self.assertEqual(len(kept) % 10, 0, "the kept text starts inside a line")
        self.assertGreater(len(kept), kept_trace.KEPT_MAX_BYTES - 20)
        self.assertLessEqual(scratch_size.charge(os.stat(self.kept)), scratch_size.KEPT_TRACE_MAX_CHARGE)

    def test_a_held_credential_drops_the_trace_in_every_form(self) -> None:
        forms = {"raw": KEY, "json": json.dumps(KEY)[1:-1], "json, slash escaped": r'made\/up \"value\"+0123',
                 "percent": "made%2Fup%20%22value%22%2B0123", "percent, lowercase": "made%2fup%20%22value%22%2b0123"}
        for name, form in forms.items():
            with self.subTest(name):
                done = self.keep(b"a\nx " + form.encode() + b" y\n", HELD)

                self.assertEqual((done.returncode, self.read()), (0, kept_trace.DROPPED_HELD))
                self.assertIn(b"trace dropped", done.stderr)
                self.assertNotIn(form.encode(), done.stdout + done.stderr)

    def test_a_short_credential_counts_too(self) -> None:
        self.keep(b"id=ab12cd\n", {"ROUTECTL_DRIVER_X_API_KEY": "ab12cd"})

        self.assertEqual(self.read(), kept_trace.DROPPED_HELD)

    def test_an_account_id_is_masked_and_the_trace_stays(self) -> None:
        account = {"ROUTECTL_DRIVER_OPENAI_ACCOUNT_ID": "made-up-account"}
        trace = b'headers=[["chatgpt-account-id","made-up-account"]]\nnext\n'

        self.keep(trace, account)
        self.assertEqual(self.read(), b'headers=[["chatgpt-account-id","[account-id]"]]\nnext\n')

        self.keep(trace + KEY.encode(), {**account, **HELD})
        self.assertEqual(self.read(), kept_trace.DROPPED_HELD)

    def test_the_aws_credential_is_looked_for(self) -> None:
        config = self.aws_config(json.dumps(AWS))
        self.keep(b"clean\n", aws_config=config)
        self.assertEqual(self.read(), b"clean\n")
        for key in kept_trace.AWS_SECRET_KEYS:
            with self.subTest(key):
                self.keep(b"x " + str(AWS[key]).encode() + b"\n", aws_config=config)

                self.assertEqual(self.read(), kept_trace.DROPPED_HELD)

    def test_an_aws_credential_that_cannot_be_read_drops_the_trace(self) -> None:
        for name, text in (("absent", None), ("not json", "x"), ("no keys", "{}"), ("a list", "[]"),
                           ("a number", json.dumps({**AWS, "SecretAccessKey": 5}))):
            with self.subTest(name):
                done = self.keep(b"clean\n", aws_config=self.aws_config(text))

                self.assertEqual((done.returncode, self.read()), (0, kept_trace.DROPPED_UNCHECKED))

    def test_a_planted_link_is_replaced_not_followed(self) -> None:
        target = os.path.join(self.root, "target")
        with open(target, "wb") as handle:
            handle.write(b"mine")
        os.symlink(target, self.kept)

        self.keep(b"trace\n")

        self.assertFalse(os.path.islink(self.kept))
        self.assertEqual(self.read(), b"trace\n")
        with open(target, "rb") as handle:
            self.assertEqual(handle.read(), b"mine")

    def test_an_unreadable_trace_is_reported(self) -> None:
        done = subprocess.run([sys.executable, KEEPER, "--dir", self.out, "--trace", os.path.join(self.root, "none")],
                              capture_output=True, check=False)

        self.assertEqual(done.returncode, 1)
        self.assertFalse(os.path.exists(self.kept))


if __name__ == "__main__":
    unittest.main()
