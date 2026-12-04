"""compiled_clients.py: the client versions compiled into routectl.

The real-tree test reads the committed crates; planted trees live in a
throwaway directory laid out like a repo root.
"""

import os
import sys
import tempfile
import unittest
from typing import Dict

HERE = os.path.dirname(os.path.abspath(__file__))
WIRE_WATCH = os.path.dirname(HERE)
REPO_ROOT = os.path.dirname(os.path.dirname(WIRE_WATCH))
sys.path.insert(0, WIRE_WATCH)

import compiled_clients  # noqa: E402

CLAUDE_REL, CLAUDE_CONST = compiled_clients.CLIENTS["claude"]
CODEX_REL, CODEX_CONST = compiled_clients.CLIENTS["codex"]


def independent_value(path: str, name: str) -> str:
    """The quoted value on the one line that begins a `const NAME` item."""
    found = []
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            words = line.split()
            if "const" not in words[:2] or words[words.index("const") + 1].rstrip(":") != name:
                continue
            found.append(line.split('"')[1])
    if len(found) != 1:
        raise AssertionError(f"{path}: expected one `const {name}` line, found {found}")
    return found[0]


def plant(root: str, files: Dict[str, str]) -> None:
    for rel, text in files.items():
        path = os.path.join(root, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as handle:
            handle.write(text)


CLAUDE_GOOD = 'const CLAUDE_CLI_VERSION: &str = "1.2.3";\n'
CODEX_GOOD = 'pub const PINNED_CODEX_VERSION: &str = "4.5.6";\n'


class RealTreeTests(unittest.TestCase):
    def test_reads_both_constants_from_the_committed_crates(self) -> None:
        expected = {
            "claude": independent_value(os.path.join(REPO_ROOT, CLAUDE_REL), CLAUDE_CONST),
            "codex": independent_value(os.path.join(REPO_ROOT, CODEX_REL), CODEX_CONST),
        }

        got = compiled_clients.read(REPO_ROOT)

        self.assertEqual(got, expected)
        self.assertNotIn(compiled_clients.UNKNOWN, got.values())


class PlantedTreeTests(unittest.TestCase):
    def read_planted(self, files: Dict[str, str]) -> Dict[str, str]:
        with tempfile.TemporaryDirectory() as root:
            plant(root, files)
            return compiled_clients.read(root)

    def test_planted_declarations_are_read(self) -> None:
        got = self.read_planted({CLAUDE_REL: CLAUDE_GOOD, CODEX_REL: CODEX_GOOD})

        self.assertEqual(got, {"claude": "1.2.3", "codex": "4.5.6"})

    def test_a_file_without_the_const_reads_unknown_with_one_warning(self) -> None:
        with tempfile.TemporaryDirectory() as root:
            plant(root, {CLAUDE_REL: "fn main() {}\n", CODEX_REL: CODEX_GOOD})
            with self.assertLogs("wire_watch.compiled_clients", level="WARNING") as logs:
                got = compiled_clients.read(root)

        self.assertEqual(got, {"claude": compiled_clients.UNKNOWN, "codex": "4.5.6"})
        self.assertEqual(len(logs.output), 1)
        self.assertIn(os.path.join(root, CLAUDE_REL), logs.output[0])
        self.assertIn(CLAUDE_CONST, logs.output[0])

    def test_two_matching_const_lines_raise(self) -> None:
        with self.assertRaises(compiled_clients.CompiledClientsError) as caught:
            self.read_planted({CLAUDE_REL: CLAUDE_GOOD, CODEX_REL: CODEX_GOOD + CODEX_GOOD})

        self.assertIn(CODEX_CONST, str(caught.exception))

    def test_uses_strings_and_comments_are_not_declarations(self) -> None:
        claude = "\n".join([
            "/// const CLAUDE_CLI_VERSION: &str = \"9.9.9\";",
            CLAUDE_GOOD.rstrip("\n"),
            "    assert_eq!(compiled_claude_cli_version(), CLAUDE_CLI_VERSION);",
            "    parse_claude_cli_version(\"claude-cli/1.2.3 (external, cli)\"),",
            "    let s = \"const CLAUDE_CLI_VERSION: &str = \\\"9.9.9\\\";\";",
            "",
        ])

        got = self.read_planted({CLAUDE_REL: claude, CODEX_REL: CODEX_GOOD})

        self.assertEqual(got["claude"], "1.2.3")


if __name__ == "__main__":
    unittest.main()
