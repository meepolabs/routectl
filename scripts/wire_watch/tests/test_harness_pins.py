"""harness_pins.py: the harness versions the capture image builds.

The reader is welded to `build.sh --dry-run`: both read the committed tree
and a planted copy of scripts/container/, and must report the same pins.
No value is hard-coded; every expected value is read from the files.
"""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from typing import Callable, Dict

HERE = os.path.dirname(os.path.abspath(__file__))
WIRE_WATCH = os.path.dirname(HERE)
REPO_ROOT = os.path.dirname(os.path.dirname(WIRE_WATCH))
sys.path.insert(0, WIRE_WATCH)

import harness_pins  # noqa: E402

CONTAINER = os.path.join(REPO_ROOT, harness_pins.CONTAINER_DIR)
DRY_RUN_KEYS = {
    "claude": "claude",
    "codex": "codex",
    "pi": "pi",
    "hermes": "hermes",
    "hermes-commit": "hermes_commit",
}
DRY_RUN_TIMEOUT_S = 60


def dry_run_pins(container: str) -> Dict[str, str]:
    """The `pin <client> <value>` lines `build.sh --dry-run` prints."""
    proc = subprocess.run(
        ["bash", os.path.join(container, "build.sh"), "--dry-run"],
        capture_output=True,
        text=True,
        timeout=DRY_RUN_TIMEOUT_S,
        check=False,
    )
    if proc.returncode != 0:
        raise AssertionError(f"build.sh --dry-run exited {proc.returncode}: {proc.stderr}")
    pins = {}
    for line in proc.stdout.splitlines():
        words = line.split(" ")
        if words[0] == "pin":
            pins[DRY_RUN_KEYS[words[1]]] = words[2]
    return pins


def as_of_line(dockerfile_text: str) -> str:
    found = re.findall(r"^ARG PINS_AS_OF=(.*)$", dockerfile_text, re.MULTILINE)
    if not found:
        raise AssertionError("the Dockerfile has no `ARG PINS_AS_OF=` line")
    return found[0]


def read_text(path: str) -> str:
    with open(path, encoding="utf-8") as handle:
        return handle.read()


def write_text(path: str, text: str) -> None:
    with open(path, "w", encoding="utf-8") as handle:
        handle.write(text)


class PlantedCopy:
    """A throwaway repo root holding a copy of scripts/container/."""

    def __init__(self, root: str) -> None:
        self.root = root
        self.container = os.path.join(root, harness_pins.CONTAINER_DIR)
        shutil.copytree(CONTAINER, self.container)
        self.dockerfile = os.path.join(self.container, harness_pins.DOCKERFILE)
        self.lock = os.path.join(self.container, harness_pins.PI_LOCK)

    def edit_dockerfile(self, edit: Callable[[str], str]) -> None:
        before = read_text(self.dockerfile)
        after = edit(before)
        if after == before:
            raise AssertionError("the planted edit changed nothing")
        write_text(self.dockerfile, after)

    def set_arg(self, name: str, value: str) -> None:
        self.edit_dockerfile(
            lambda text: re.sub(
                rf"^ARG {name}=.*$", f"ARG {name}={value}", text, count=1, flags=re.MULTILINE
            )
        )

    def drop_arg(self, name: str) -> None:
        self.edit_dockerfile(
            lambda text: re.sub(rf"^ARG {name}=.*\n", "", text, flags=re.MULTILINE)
        )

    def set_pi_version(self, version: str) -> None:
        lock = json.loads(read_text(self.lock))
        lock["packages"][harness_pins.PI_PACKAGE]["version"] = version
        write_text(self.lock, json.dumps(lock, indent=2) + "\n")


class CommittedTreeTests(unittest.TestCase):
    def test_reader_equals_the_dry_run_pins_plus_pins_as_of(self) -> None:
        expected = dry_run_pins(CONTAINER)
        expected["as_of"] = as_of_line(read_text(os.path.join(CONTAINER, harness_pins.DOCKERFILE)))

        got = harness_pins.read(REPO_ROOT)

        self.assertEqual(got, expected)
        self.assertEqual(tuple(got), harness_pins.KEYS)


class PlantedCopyTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.copy = PlantedCopy(self.tmp.name)
        self.committed = harness_pins.read(REPO_ROOT)

    def test_reader_and_dry_run_both_report_planted_codex_and_pi(self) -> None:
        codex = self.committed["codex"] + "-planted"
        pi = self.committed["pi"] + "-planted"
        self.copy.set_arg("CODEX_VERSION", codex)
        self.copy.set_pi_version(pi)

        got = harness_pins.read(self.copy.root)
        dry = dry_run_pins(self.copy.container)

        self.assertEqual((got["codex"], got["pi"]), (codex, pi))
        self.assertEqual((dry["codex"], dry["pi"]), (codex, pi))
        self.assertEqual({k: v for k, v in got.items() if k != "as_of"}, dry)

    def test_the_first_arg_default_wins_as_in_build_sh(self) -> None:
        later = f"\nARG CODEX_VERSION={self.committed['codex']}-later\n"
        self.copy.edit_dockerfile(lambda text: text + later)

        got = harness_pins.read(self.copy.root)

        self.assertEqual(got["codex"], self.committed["codex"])
        self.assertEqual(dry_run_pins(self.copy.container)["codex"], self.committed["codex"])

    def fresh_copy(self) -> PlantedCopy:
        return PlantedCopy(tempfile.mkdtemp(dir=self.tmp.name))

    def assert_refused(self, copy: PlantedCopy, needle: str) -> None:
        with self.assertRaises(harness_pins.HarnessPinsError) as caught:
            harness_pins.read(copy.root)
        self.assertIn(needle, str(caught.exception))

    def test_a_missing_pin_raises(self) -> None:
        for name in ("PINS_AS_OF", "CLAUDE_VERSION", "CODEX_VERSION", "HERMES_VERSION", "HERMES_COMMIT"):
            with self.subTest(name=name):
                copy = self.fresh_copy()
                copy.drop_arg(name)
                self.assert_refused(copy, f"ARG {name}")

    def test_an_empty_default_raises(self) -> None:
        self.copy.set_arg("CODEX_VERSION", "")

        self.assert_refused(self.copy, "ARG CODEX_VERSION")

    def test_a_bad_pins_as_of_raises(self) -> None:
        for value in ("2026-1-1", "2026-02-30", "2026-10-12 ", "yesterday"):
            with self.subTest(value=value):
                self.copy.set_arg("PINS_AS_OF", value)
                self.assert_refused(self.copy, "PINS_AS_OF")

    def test_a_pin_build_sh_would_refuse_raises(self) -> None:
        for name, value in (("CLAUDE_VERSION", "1.2.3_x"), ("HERMES_VERSION", "-v1")):
            with self.subTest(name=name):
                copy = self.fresh_copy()
                copy.set_arg(name, value)
                self.assert_refused(copy, "not a valid pin")

    def test_a_bad_hermes_commit_raises(self) -> None:
        self.copy.set_arg("HERMES_COMMIT", self.committed["hermes_commit"].upper())

        self.assert_refused(self.copy, "HERMES_COMMIT")

    def test_an_unreadable_pi_lock_raises(self) -> None:
        cases: Dict[str, Callable[[str], None]] = {
            "missing": os.remove,
            "not-json": lambda path: write_text(path, "{"),
            "no-pi-entry": lambda path: write_text(path, '{"packages": {}}'),
            "non-string": lambda path: write_text(
                path, json.dumps({"packages": {harness_pins.PI_PACKAGE: {"version": 1}}})
            ),
        }
        for label, spoil in cases.items():
            with self.subTest(case=label):
                copy = self.fresh_copy()
                spoil(copy.lock)
                self.assert_refused(copy, copy.lock)


if __name__ == "__main__":
    unittest.main()
