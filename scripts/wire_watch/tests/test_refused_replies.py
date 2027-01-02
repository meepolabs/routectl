"""Why routectl refused a reply: from the trace, through the real evidence
writer, to report.md.

testdata/refused-replies.trace.log holds lines a debug build of the daemon wrote
on loopback stubs, one request per id `<alias>-<streamed>`, copied verbatim
and cut to the lines the reader looks at. `single` has one target that
refuses, `chain` a second one that answers, `twobad` two that refuse, `mid`
in `midcut` refuses after content was sent, and `cutone` and `cutchain` start
with a whole reply that was cut off, which is no refusal.
"""

from __future__ import annotations

import json
import os
import re
import sys
import tempfile
import unittest
from collections import Counter
from typing import Dict, List, Optional
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
WIRE_WATCH = os.path.dirname(HERE)
REPO = os.path.abspath(os.path.join(WIRE_WATCH, "..", ".."))
sys.path.insert(0, HERE)
sys.path.insert(0, WIRE_WATCH)

import report_cells as rc  # noqa: E402
from test_request_errors import build, translated  # noqa: E402

import cell_evidence  # noqa: E402
import evidence  # noqa: E402
import mdtext  # noqa: E402
import refused_replies  # noqa: E402
import report  # noqa: E402
import traffic_md  # noqa: E402
from ledger import CellState, Outcome  # noqa: E402

RECORDED = os.path.join(WIRE_WATCH, "testdata", "refused-replies.trace.log")
CRATES = os.path.join(REPO, "crates")
DEFECT = "choices[0].index: expected u32, found string"
SECTION = "## Refused replies"


def recorded_lines(request: Optional[str] = None) -> List[str]:
    with open(RECORDED, encoding="utf-8") as handle:
        return [line for line in handle if request is None or f"request_id={request}\x1b" in line]


def rows_of(text: str) -> List[Dict[str, object]]:
    with tempfile.TemporaryDirectory() as tmp:
        path = os.path.join(tmp, "trace.log")
        with open(path, "w", encoding="utf-8") as handle:
            handle.write(text)
        return cell_evidence.scan(path).refused


def line(target: str, message: str, fields: str, request: str = "r-1", spans: str = "") -> str:
    return (f"2026-10-12T17:52:46.300000Z  WARN request{{method=POST path=/v1/x request_id={request}}}{spans}: "
            + rc.styled(target) + f" {message}{fields}\n")


def sent(request: str = "r-1") -> str:
    return line(refused_replies.SENT_TARGET, refused_replies.SENT_MESSAGE, 'provider_kind="k" body={}', request)


def walked_on(error: str, request: str = "r-1") -> str:
    return line(refused_replies.ROUTER_TARGET, refused_replies.WALKED_ON_MESSAGE,
                f'provider="p" model=m state_key=s error={error}', request)


def refusal(reason: str, request: str = "r-1") -> str:
    return sent(request) + walked_on(f'NormalizeResponse("p", {json.dumps(reason)})', request)


class RecordedTraceTests(unittest.TestCase):
    def test_each_recorded_refusal_counts_once(self) -> None:
        for request, count in {
            "single-false": 1, "single-true": 1, "chain-false": 1, "chain-true": 1, "twobad-false": 2,
            "twobad-true": 2, "midcut-false": 1, "midcut-true": 1, "cutone-true": 1,
        }.items():
            with self.subTest(request):
                self.assertEqual(rows_of("".join(recorded_lines(request))), [{"reason": DEFECT, "count": count}])

    def test_a_reply_that_was_cut_off_is_no_refusal(self) -> None:
        for request in ("cutone-false", "cutchain-false"):
            with self.subTest(request):
                lines = "".join(recorded_lines(request))
                self.assertIn("error decoding response body", lines)
                self.assertEqual(rows_of(lines), [])

    def test_requests_that_overlap_are_told_apart(self) -> None:
        by_request = [recorded_lines("single-false"), recorded_lines("twobad-true"), recorded_lines("chain-false")]
        mixed = [lines[i] for i in range(max(map(len, by_request))) for lines in by_request if i < len(lines)]

        self.assertEqual(rows_of("".join(mixed)), [{"reason": DEFECT, "count": 4}])


class ReaderTests(unittest.TestCase):
    CLASS = ' class=StreamErrorClass { anthropic_type: "a", openai_type: "b", openai_code: "c" }'

    def test_every_error_shape_that_holds_a_defect_is_read(self) -> None:
        upstream = ('Upstream { provider: "p", status: 502, body_excerpt: "x, reply_defect: missing }", body_len: 3, '
                    'retry_after: None, upstream_type: None, upstream_code: None, upstream_request_id: None, '
                    'upstream_reason: None, scope_row: None%s }')
        rows = [
            ("whole reply", 'NormalizeResponse("p", "id: missing")', "id: missing"),
            ("stream", 'Streaming("type: missing")', "type: missing"),
            ("a quoted member name", 'Streaming("a\\"b: missing")', 'a"b: missing'),
            ("upstream", upstream % ", reply_defect: usage: expected object, found array",
             "usage: expected object, found array"),
            ("upstream without one", upstream % "", None),
            ("free text", 'NormalizeResponse("p", "error decoding response body")', None),
            ("another error", 'Auth("id: missing")', None),
        ]
        for name, error, reason in rows:
            with self.subTest(name):
                want = [] if reason is None else [{"reason": reason, "count": 1}]
                self.assertEqual(rows_of(walked_on(error)), want)

    def test_text_in_a_quoted_field_is_never_the_reason(self) -> None:
        """On both router lines, in every field of the error that can hold the
        provider's text; the control is the same error with a defect."""
        spelled = ", reply_defect: any provider sentence 12345: missing } returned_class="
        ended = ' returned_class="server_error" returned_status=Some(503) returned_from="this_attempt"'
        error = ('Upstream {{ provider: "p", status: 503, body_excerpt: {body}, body_len: 3, retry_after: None, '
                 'upstream_type: {kind}, upstream_code: {code}, upstream_request_id: {id}, upstream_reason: None, '
                 'scope_row: None{defect} }}')
        cases = [(message, tail, defect, rows)
                 for message, tail in ((refused_replies.WALKED_ON_MESSAGE, ""),
                                       (refused_replies.EXHAUSTED_MESSAGE, ended))
                 for defect, rows in (("", []),
                                      (", reply_defect: id: missing", [{"reason": "id: missing", "count": 1}]))]
        plain = {"body": '"x"', "kind": "None", "code": "None", "id": "None"}
        for field in plain:
            for quote in ("", '\\"'):
                text = json.dumps("a" + quote + spelled + quote)
                held = {**plain, field: text if field == "body" else f"Some({text})"}
                for message, tail, defect, want in cases:
                    with self.subTest(field=field, quote=quote, message=message, defect=defect):
                        fields = f'provider="p" model=m state_key=s error={error.format(**held, defect=defect)}{tail}'
                        self.assertEqual(rows_of(line(refused_replies.ROUTER_TARGET, message, fields)), want)

    def test_an_error_whose_text_is_shown_as_lengths_is_read(self) -> None:
        """The lines of a daemon run with ROUTECTL_LOG_REDACT_PROMPTS on, for
        an error with a type and a code that are no labels; the control is the
        same line with a defect."""
        body = json.dumps(json.dumps({"error": {"code": "<redacted len=13>", "message": "<redacted len=40>",
                                                "type": "<redacted len=13>"}}, separators=(",", ":")))
        error = ('Upstream { provider: "openai-compat:p", status: 503, body_excerpt: %s, body_len: 116, '
                 'retry_after: None, upstream_type: Some("<redacted len=13>"), '
                 'upstream_code: Some("<redacted len=13>"), upstream_request_id: None, upstream_reason: None, '
                 'scope_row: None%%s }') % body
        walked = 'provider="p" model=m state_key=s error=' + error
        ended = ' returned_class="server_error" returned_status=Some(503) returned_from="this_attempt"'
        for target, message, fields, defect in (
            (refused_replies.ROUTER_TARGET, refused_replies.WALKED_ON_MESSAGE, walked, ", reply_defect: id: missing"),
            (refused_replies.ROUTER_TARGET, refused_replies.EXHAUSTED_MESSAGE, walked + ended,
             ", reply_defect: id: missing"),
            (refused_replies.HANDLER_TARGET, refused_replies.SANITIZED_MESSAGE,
             'provider=openai-compat:p status=503 upstream_type=Some("<redacted len=13>")%s', " reason=id: missing"),
        ):
            for held, want in (("", []), (defect, [{"reason": "id: missing", "count": 1}])):
                with self.subTest(message=message, defect=held):
                    self.assertEqual(rows_of(sent() + line(target, message, fields % held)), want)

    def test_a_member_name_that_spells_a_field_stays_in_the_path(self) -> None:
        stream = 'kind="rejected_chunk" reason=%s detail=upstream stream error' + self.CLASS
        for message, fields, reason in (
            (refused_replies.STREAM_FAILED_MESSAGE, stream, "x: missing detail=y: missing"),
            (refused_replies.SANITIZED_MESSAGE, 'kind="rejected_chunk" reason=%s', "x reason=y: missing"),
            (refused_replies.NOT_NORMALIZED_MESSAGE, "provider=p detail=%s", "x detail=y: missing"),
        ):
            with self.subTest(message):
                got = rows_of(sent() + line(refused_replies.HANDLER_TARGET, message, fields % reason))
                self.assertEqual(got, [{"reason": reason, "count": 1}])
        for error, reason in (
            ('Streaming("x returned_class=y: missing")', "x returned_class=y: missing"),
            ('Upstream { provider: "p", scope_row: None, reply_defect: x, reply_defect: y: missing }',
             "x, reply_defect: y: missing"),
        ):
            with self.subTest(error):
                self.assertEqual(rows_of(walked_on(error)), [{"reason": reason, "count": 1}])

    def test_every_handler_line_is_read_when_the_router_logged_nothing(self) -> None:
        rows = [
            (refused_replies.STREAM_FAILED_MESSAGE,
             'kind="rejected_chunk" reason=id: missing detail=upstream stream error' + self.CLASS, "id: missing"),
            (refused_replies.STREAM_FAILED_MESSAGE,
             'kind="rejected_chunk" reason=id: missing detail=upstream stream error (HTTP 0)' + self.CLASS,
             "id: missing"),
            (refused_replies.STREAM_FAILED_MESSAGE,
             'kind="provider_error" detail=upstream stream error (HTTP 503): x reason=id: missing detail=upstream '
             'stream error' + self.CLASS, None),
            (refused_replies.NOT_NORMALIZED_MESSAGE, "provider=p detail=id: missing", "id: missing"),
            (refused_replies.SANITIZED_MESSAGE, 'kind="rejected_chunk" reason=id: missing', "id: missing"),
            (refused_replies.SANITIZED_MESSAGE, "provider=p status=502 upstream_type=None reason=missing", "missing"),
            (refused_replies.SANITIZED_MESSAGE,
             'provider=p status=503 upstream_type=Some("server_error") reason=missing', "missing"),
            (refused_replies.SANITIZED_MESSAGE, 'provider=p status=502 upstream_type=Some("x reason=missing")', None),
            (refused_replies.SANITIZED_MESSAGE,
             "provider=p status=0 upstream_type=None error=connect failed reason=missing", None),
            (refused_replies.SANITIZED_MESSAGE, "missing", None),
        ]
        for message, fields, reason in rows:
            with self.subTest(fields):
                want = [] if reason is None else [{"reason": reason, "count": 1}]
                self.assertEqual(rows_of(sent() + line(refused_replies.HANDLER_TARGET, message, fields)), want)

    def test_a_rate_limit_logged_late_settles_no_later_attempt(self) -> None:
        """The first target answers 429; its line comes once a later one serves."""
        late = line(refused_replies.ROUTER_TARGET, refused_replies.WALKED_ON_MESSAGE,
                    'provider="p" model=m state_key=s status=429 refused_attempts=1')
        error = 'NormalizeResponse("p", "id: missing")'
        exhausted = line(refused_replies.ROUTER_TARGET, refused_replies.EXHAUSTED_MESSAGE,
                         f'provider="p" model=m state_key=s error={error} returned_class="refused_reply" '
                         'returned_status=None returned_from="this_attempt"')
        in_stream = line(refused_replies.HANDLER_TARGET, refused_replies.STREAM_FAILED_MESSAGE,
                         'kind="rejected_chunk" reason=id: missing detail=upstream stream error' + self.CLASS)
        whole = line(refused_replies.HANDLER_TARGET, refused_replies.NOT_NORMALIZED_MESSAGE,
                     "provider=p detail=id: missing")
        for name, trace, count in (
            ("then refused in the stream", sent() * 2 + late + in_stream, 1),
            ("then refused, walked on and exhausted", sent() * 2 + walked_on(error) + sent() + exhausted + whole, 2),
            ("then refused, walked on and refused in the stream",
             sent() * 2 + walked_on(error) + sent() + late + in_stream, 2),
            ("then answered", sent() * 2 + late, 0),
        ):
            with self.subTest(name):
                self.assertEqual(rows_of(trace), [{"reason": "id: missing", "count": count}] if count else [])

    def test_free_text_that_spells_a_refusal_counts_nothing(self) -> None:
        good = walked_on('Streaming("id: missing")')
        self.assertEqual(len(rows_of(good)), 1)
        spelled = cell_evidence.ANSI.sub("", good).strip()
        for name, text in (
            ("a request body", line(refused_replies.SENT_TARGET, "ingress request body ", "body=" + spelled)),
            ("a span value", line(refused_replies.SENT_TARGET, "x", "", spans=":messages{alias=" + spelled + "}")),
            ("an unstyled line", spelled + "\n"),
        ):
            with self.subTest(name):
                self.assertEqual(rows_of(text), [])

    def test_rows_are_ordered_and_bounded(self) -> None:
        many = "".join(refusal(f"m{n:02d}: missing") for n in range(20)) + refusal("m07: missing")

        rows = rows_of(many)

        self.assertEqual(rows[0], {"reason": "m07: missing", "count": 2})
        self.assertEqual(len(rows), refused_replies.MAX_ROWS)
        self.assertEqual(rows[-1], {"reason": None, "count": 5})
        self.assertEqual(sum(int(str(row["count"])) for row in rows), 21)

    def test_a_long_reason_keeps_its_end(self) -> None:
        got = str(rows_of(refusal("\u00e9" * 300 + ": missing"))[0]["reason"])

        self.assertLessEqual(len(json.dumps(got)), refused_replies.REASON_MAX_JSON_BYTES)
        self.assertTrue(got.startswith("...") and got.endswith(": missing"), got)


@unittest.skipUnless(os.path.isdir(CRATES), "crates/ absent: no source to weld against")
class WeldTests(unittest.TestCase):
    def source(self, *path: str) -> str:
        with open(os.path.join(CRATES, *path), encoding="utf-8") as handle:
            return handle.read()

    def test_the_targets_and_messages_are_the_emitters(self) -> None:
        handler = self.source("routectl-cli", "src", "handlers", "ingress_handle.rs")
        router = self.source("routectl-router", "src", "router", "dispatch_loop.rs")
        for message, text in (
            (refused_replies.STREAM_FAILED_MESSAGE, handler), (refused_replies.NOT_NORMALIZED_MESSAGE, handler),
            (refused_replies.SANITIZED_MESSAGE, handler), (refused_replies.WALKED_ON_MESSAGE, router),
            (refused_replies.EXHAUSTED_MESSAGE, router),
            (refused_replies.SENT_MESSAGE, self.source("routectl-core", "src", "log_safe.rs")),
        ):
            with self.subTest(message):
                self.assertIn(f'"{message.rstrip()}"', text)
        self.assertEqual(refused_replies.HANDLER_TARGET, "routectl_cli::handlers::ingress_handle")
        self.assertEqual(refused_replies.ROUTER_TARGET, "routectl_router::router::dispatch_loop")

    def test_the_fields_read_are_the_emitters_in_order(self) -> None:
        handler = self.source("routectl-cli", "src", "handlers", "ingress_handle.rs")
        router = self.source("routectl-router", "src", "router", "dispatch_loop.rs")
        self.assertRegex(handler, r"kind = e\.stream_failure_kind\(\)\.as_str\(\),\s+reason = [^\n]+\s+"
                                  r"detail = %safe_msg,\s+class = \?class,\s+\"upstream stream error -- ")
        self.assertIn('format!("upstream stream error (HTTP {status})")', handler)
        self.assertIn('_ => "upstream stream error".to_string()', handler)
        self.assertRegex(self.source("routectl-cli", "src", "ingress", "mod.rs"),
                         r"pub struct StreamErrorClass \{\s+pub anthropic_type: String,\s+pub openai_type: String,"
                         r"\s+pub openai_code: String,\s+\}")
        self.assertRegex(handler, r'detail = %safe_detail,\s+"response normalization failed')
        self.assertRegex(handler, r'reason = e\.reply_defect\(\)[^\n]+\s+"upstream error sanitized')
        self.assertRegex(router, r'tracing::warn!\(provider, [^\n]+ error = \?error, "fallback to next"\)')
        self.assertRegex(router, r"Ok\(out\) => \{\s+chain_err\.rate_limits\.settle_served\(")
        self.assertRegex(router, r'tracing::info!\(\s+provider = [^\n]+\s+model = [^\n]+\s+state_key = [^\n]+'
                                 r'\s+status = 429_u16,\s+refused_attempts = [^\n]+\s+"fallback to next",\s+\);')
        self.assertEqual(router.count('"fallback to next"'), 2)
        self.assertRegex(router, r"error = \?error,\s+returned_class = [^\n]+\s+returned_status = \?[^\n]+"
                                 r"\s+returned_from = [^\n]+\s+refusal = [^\n]+\s+\"chain exhausted")
        self.assertRegex(handler, r"status = \*status,\s+upstream_type = \?upstream_type\.as_deref\(\)"
                                  r"\.map\(routectl_core::upstream_label_for_log\),\s+(//[^\n]+\s+)*error = ")
        self.assertRegex(self.source("routectl-core", "src", "error.rs"),
                         r'\.field\("scope_row", [^\n]+;\s+if let Some\(defect\) = self\.reply_defect\(\) \{'
                         r'\s+out\.field\("reply_defect", [^\n]+;\s+\}\s+out\.finish\(\)')

    def test_the_wording_is_reply_defects(self) -> None:
        """Every fixed text a defect is built with, wherever in the crates."""
        core = self.source("routectl-core", "src", "reply_defect.rs")
        found = set(re.findall(r'Self::whole\("([^"]+)"\)', core)) | set(re.findall(r'f\.write_str\("([^"]+)"\)', core))
        for crate in ("routectl-core", "routectl-providers", "routectl-router", "routectl-cli"):
            for folder, _, names in os.walk(os.path.join(CRATES, crate, "src")):
                for name in names:
                    if name.endswith(".rs") and "test" not in name:
                        text = self.source(os.path.relpath(os.path.join(folder, name), CRATES))
                        found |= set(re.findall(r'ReplyDefect::whole\(\s*"([^"]+)"', text))
                        found |= set(re.findall(r'ReplyDefect::at\(\s*"[^"]+",\s*"([^"]+)"', text))
        # Suffixes of the mismatch form, whose own words the pattern takes.
        suffixes = {" out of range", " not accepted"}
        self.assertLessEqual(suffixes, found)
        self.assertEqual(found - suffixes, set(refused_replies.FIXED_FAULTS))
        for form in ('"expected {expected}, found {found}"', '"unexpected shape, found {found}"',
                     '"{what} JSON at line {line} column {column}"', '"incomplete" } else { "invalid"'):
            with self.subTest(form):
                self.assertIn(form, core)

    def test_every_composed_form_reads_as_a_fault(self) -> None:
        for text in ("expected u32, found negative integer out of range", "expected string, found string not accepted",
                     "unexpected shape, found another type", "incomplete JSON at line 1 column 52"):
            with self.subTest(text):
                self.assertEqual(rows_of(refusal("a.b: " + text)), [{"reason": "a.b: " + text, "count": 1}])


class ScrubTests(unittest.TestCase):
    HELD = "plainheldvalue0123456789"

    def refused(self, reason: str) -> List[Dict[str, object]]:
        with tempfile.TemporaryDirectory() as tmp:
            trace = os.path.join(tmp, "trace.log")
            with open(trace, "w", encoding="utf-8") as handle:
                handle.write(refusal(reason) + refusal("id: missing"))
            with mock.patch.dict(os.environ, {"ROUTECTL_DRIVER_OLLAMA_API_KEY": self.HELD}):
                return cell_evidence.scrub_upstream_text(cell_evidence.scan(trace), tmp)[1]

    def test_a_member_name_that_is_a_credential_is_not_written(self) -> None:
        for name, member in (("held", self.HELD), ("key-shaped", "sk-" + "ant-api03-" + "Q" * 40)):
            with self.subTest(name):
                got = Counter(str(row["reason"]) for row in self.refused(member + ": missing"))

                self.assertEqual(got, {cell_evidence.EXCERPT_OMITTED: 1, "id: missing": 1})


class HeldValueTests(unittest.TestCase):
    """A held value an error body carries escaped. No shape rule knows it."""

    HELD = r"plain/held+value%2F01\n23456789"
    FORMS = {
        "raw": r"plain/held+value%2F01\n23456789",
        "percent, upper case": "plain%2Fheld%2Bvalue%252F01%5Cn23456789",
        "percent, lower case": "plain%2fheld%2bvalue%252F01%5cn23456789",
        "percent, its own escape left": r"plain/held%2Bvalue%2F01\n23456789",
        "percent, a letter": "%70lain%2Fheld%2Bvalue%252F01%5Cn23456789",
        "json, slash escaped": r"plain\/held+value%2F01\\n23456789",
        "json, slash plain": r"plain/held+value%2F01\\n23456789",
        "json, upper case": r"plain\u002Fheld\u002Bvalue%2F01\u005Cn23456789",
        "json, lower case": r"plain\u002fheld\u002bvalue%2F01\u005cn23456789",
        "json, a letter": r"\u0070lain/held+value%2F01\\n23456789",
        "json in json": r"plain\\\/held+value%2F01\\\\n23456789",
        "percent in json": r"plain\u00252Fheld%2Bvalue%252F01%5Cn23456789",
        "json in percent": r"plain%5C%2Fheld%2Bvalue%252F01%5C%5Cn23456789",
    }

    def excerpts(self, bodies: List[str], held: str) -> List[object]:
        found = [({"excerpt": body}, cell_evidence.ErrorBody(body, body)) for body in bodies]
        with tempfile.TemporaryDirectory() as tmp:
            with mock.patch.dict(os.environ, {"ROUTECTL_DRIVER_OLLAMA_API_KEY": held}, clear=False):
                return [row["excerpt"] for row in cell_evidence.scrub_excerpts(found, tmp)]

    def test_a_held_value_is_omitted_in_every_spelling(self) -> None:
        bodies = ['{"message":"key ' + form + ' refused"}' for form in self.FORMS.values()]

        omitted = self.excerpts(bodies, self.HELD)
        control = self.excerpts(bodies, "another/held+value%2F0123456789")

        for name, body, got, unheld in zip(self.FORMS, bodies, omitted, control):
            with self.subTest(name):
                self.assertEqual(unheld, body)
                self.assertEqual(got, cell_evidence.EXCERPT_OMITTED)

    def test_percent_escapes_are_undone_only_where_they_are_whole(self) -> None:
        rows = {
            "lone percent": ("100% of", "100% of"), "percent at the end": ("a%", "a%"),
            "truncated": ("a%4", "a%4"), "truncated before a whole one": ("%4%41", "%4A"),
            "not hex": ("%zz%4g%g4", "%zz%4g%g4"), "percent before a whole one": ("%%41", "%A"),
            "upper case": ("%2F%5C", "/\\"), "lower case": ("%2f%5c", "/\\"), "one layer": ("%2541", "%41"),
            "two bytes": ("%C3%a9", "\u00e9"), "not utf-8": ("a%ffb%C3", "a\ufffdb\ufffd"),
            "raw text beside": ("\u00e9%41\ud83d", "\u00e9A\ud83d"),
        }
        for name, (text, expected) in rows.items():
            with self.subTest(name):
                self.assertEqual(cell_evidence._percent_unescaped(text), expected)

    def test_a_held_value_beside_broken_percent_escapes_is_omitted(self) -> None:
        for name, before, after in (("lone", "100% ", "%"), ("truncated", "%4 ", "%4"), ("not hex", "%zz", "%zz"),
                                    ("not utf-8", "%ff", "%C3")):
            with self.subTest(name):
                body = before + "plain%2Fvalue0123456789" + after
                self.assertEqual(self.excerpts([body], "plain/value0123456789"), [cell_evidence.EXCERPT_OMITTED])

    def test_a_held_value_after_an_escaped_backslash_or_percent_is_omitted(self) -> None:
        for name, held, body in (("backslash", "nplain/value0123456789", r"C:\\nplain\/value0123456789"),
                                 ("percent", "41plain/value0123456789", "100%2541plain%2Fvalue0123456789")):
            with self.subTest(name):
                self.assertNotIn(held, body)
                self.assertEqual(self.excerpts([body], held), [cell_evidence.EXCERPT_OMITTED])

    def test_a_body_with_more_layers_than_are_undone_is_omitted(self) -> None:
        within = "%" + "25" * (cell_evidence.UNESCAPE_MAX_ROUNDS - 1)
        past = "%" + "25" * (cell_evidence.UNESCAPE_MAX_ROUNDS + 1)

        self.assertEqual(self.excerpts([within, past], self.HELD), [within, cell_evidence.EXCERPT_OMITTED])

    def test_an_escaped_body_without_the_held_value_is_kept_as_traced(self) -> None:
        bodies = [r'{"message":"see https:\/\/a.example\/x%2Fy, 100% of \u0022plain\/held\u0022"}',
                  r"cut short plain%2Fheld%2Bvalue%252F01%5Cn2345678", r"C:\dir\new %zz %2 \u00 \x1b", ""]

        self.assertEqual(self.excerpts(bodies, self.HELD), bodies)


class ResultReaderTests(unittest.TestCase):
    def read(self, **edit: object) -> object:
        with tempfile.TemporaryDirectory() as tmp:
            rc.write_evidence(tmp, translated("x", errors=(refusal("id: missing"),)))
            path = os.path.join(tmp, evidence.EVIDENCE_DIRNAME, evidence.RESULT_NAME)
            with open(path, encoding="utf-8") as handle:
                doc = json.load(handle)
            doc.update(edit)
            if edit.get("refused_replies") == "absent":
                del doc["refused_replies"]
            with open(path, "w", encoding="utf-8") as handle:
                json.dump(doc, handle)
            read = evidence.read_cell(tmp)
            return (read.reason if isinstance(read, evidence.Incomplete) else None,
                    evidence.read_refused_replies(os.path.dirname(path)))

    def test_the_result_reads_back(self) -> None:
        self.assertEqual(self.read(), (None, (evidence.RefusedReply("id: missing", 1),)))

    def test_a_result_of_an_older_writer_is_still_complete_and_says_nothing(self) -> None:
        self.assertEqual(self.read(refused_replies="absent"), (None, None))

    def test_a_malformed_list_is_a_corrupt_result(self) -> None:
        for bad in ({}, [1], [{"reason": "x"}], [{"reason": "x", "count": 0}], [{"reason": "x", "count": True}],
                    [{"reason": 1, "count": 1}], [{"reason": "x", "count": 1}] * 17):
            with self.subTest(bad):
                self.assertEqual(self.read(refused_replies=bad), (evidence.IncompleteReason.RESULT_CORRUPT, None))


class ReportTests(unittest.TestCase):
    def built(self, *plans: rc.CellPlan) -> report.Built:
        with tempfile.TemporaryDirectory() as tmp:
            return build(os.path.join(tmp, "run"), plans)

    def section(self, built: report.Built) -> str:
        return built.files[report.REPORT_MD].split(SECTION + "\n", 1)[1].split("\n## ", 1)[0]

    def test_a_refusal_another_target_answered_shows_and_changes_nothing_else(self) -> None:
        good, got = self.built(translated("x")), self.built(translated("x", errors=(refusal(DEFECT),) * 2))

        cell = mdtext.esc(got.results[0].entry.spec.id)
        self.assertIn(f"| {cell} | PASS | {mdtext.esc(DEFECT)} | 2 |", self.section(got))
        self.assertIn("- none", self.section(good))
        self.assertEqual(got.files[report.CELLS_JSONL].splitlines()[1:], good.files[report.CELLS_JSONL].splitlines()[1:])
        self.assertEqual(got.complete, good.complete)

    def test_a_refusal_shows_whatever_the_cell_ended_as(self) -> None:
        errors = (refusal("id: missing"),)
        got = self.built(
            translated("error", errors=errors, ok=0, request_errors={"refused-reply": 1}, rc=4, driver_rc=1),
            translated("stopped", errors=errors, state=CellState.TIMEOUT, stopped_evidence=True, driver_rc=None),
            translated("no-health", errors=errors, health_status="curl exit 28"),
        )

        self.assertEqual([r.outcome for r in got.results], [Outcome.FINDING, Outcome.TIMEOUT, Outcome.INCOMPLETE])
        self.assertEqual(self.section(got).count("| id\\x3a missing | 1 |"), 3)

    def test_a_cell_that_cannot_say_is_not_listed(self) -> None:
        silent = translated("stopped", state=CellState.TIMEOUT, driver_rc=None)

        built = self.built(translated("x"), silent)

        self.assertIsNone(built.results[1].refused_replies)
        self.assertIn("- none", self.section(built))

    def test_hostile_member_names_are_escaped_whole_and_reach_the_scrub_check(self) -> None:
        name = "a|b](http://h.example)\u00e9" * 6
        got = self.built(translated("x", errors=(refusal(name + ": missing"),)))

        row = next(l for l in self.section(got).splitlines() if "missing" in l)
        self.assertNotIn("http://", row)
        self.assertNotIn(mdtext.TRUNCATED, row)
        self.assertTrue(row.endswith("missing | 1 |"), row)
        self.assertTrue(any(t.endswith(": missing") for t in got.raw_texts))

    def test_the_cap_holds_the_longest_escaped_reason(self) -> None:
        self.assertGreaterEqual(traffic_md.REFUSED_REASON_CAP, 4 * refused_replies.REASON_MAX_JSON_BYTES)


if __name__ == "__main__":
    unittest.main()
