"""mdtext.code: code spans for version and commit tokens."""

import os
import re
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))

import mdtext  # noqa: E402
from ledger import COMMIT_RE, VERSION_RE  # noqa: E402

COMMIT = "0123456789abcdef0123456789abcdef01234567"
# Accepts any text, so a refusal can only come from code()'s own rules.
ANY_TEXT = re.compile(r".*", re.DOTALL)


class CodeSpanTests(unittest.TestCase):
    def test_accepts_version_and_commit(self) -> None:
        rows = [
            ("version", "2.1.332", VERSION_RE, "`2.1.332`"),
            ("version with build", "0.4.0+git-1_rc", VERSION_RE, "`0.4.0+git-1_rc`"),
            ("commit", COMMIT, COMMIT_RE, "`" + COMMIT + "`"),
        ]
        for name, text, pattern, want in rows:
            with self.subTest(name):
                got = mdtext.code(text, pattern)
                self.assertIsInstance(got, mdtext.Md)
                self.assertEqual(got, want)

    def test_refuses_non_token(self) -> None:
        rows = [
            ("pattern miss", "-2.1.332", VERSION_RE),
            ("commit pattern miss", COMMIT.upper(), COMMIT_RE),
            ("empty", "", ANY_TEXT),
            ("backtick", "2.1`x", ANY_TEXT),
            ("space", "2.1 x", ANY_TEXT),
            ("pipe", "2.1|x", ANY_TEXT),
            ("newline", "2.1\nx", ANY_TEXT),
            ("non-ASCII", "2.1\u00e9", ANY_TEXT),
        ]
        for name, text, pattern in rows:
            with self.subTest(name):
                with self.assertRaises(ValueError):
                    mdtext.code(text, pattern)

    def test_code_span_is_a_report_line(self) -> None:
        line = mdtext.cat(mdtext.lit("| claude | "), mdtext.code("2.1.332", VERSION_RE), mdtext.lit(" |"))
        self.assertEqual(mdtext.lines_text([line]), "| claude | `2.1.332` |\n")


if __name__ == "__main__":
    unittest.main()
