"""ledger.py: the cell state machine and the atomic run.json."""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from dataclasses import replace
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
WIRE_WATCH = os.path.dirname(HERE)
SCHEMA1_SAMPLE = os.path.join(WIRE_WATCH, "testdata", "run-schema1.json")
SCHEMA2_SAMPLE = os.path.join(WIRE_WATCH, "testdata", "run-schema2.json")
sys.path.insert(0, WIRE_WATCH)

import inputs_fixture  # noqa: E402
import ledger  # noqa: E402
from ledger import CellSpec, CellState, LedgerError, ModelTier, Outcome, RunIdentity, RunLedger  # noqa: E402

INPUTS = inputs_fixture.run_inputs()


def spec(cell_id: str = "codex.openai-responses.base-url.fixture-codex.plain-turn-01") -> CellSpec:
    return CellSpec(
        id=cell_id,
        driver="codex.sh",
        expected_ingress="openai-responses",
        lane="openai-responses",
        connection_mode="base-url",
        providers=("openai",),
        key_file=None,
        model="fixture-codex",
        tier=ModelTier.PRIMARY,
        case="plain-turn-01",
    )


def one_cell() -> RunLedger:
    return RunLedger.new(INPUTS, [spec()])


CELL = spec().id

# (path of transitions from PENDING, final kwargs) for every reachable state.
REACH = {
    CellState.PENDING: [],
    CellState.RUNNING: [(CellState.RUNNING, {})],
    CellState.EXITED: [(CellState.RUNNING, {}), (CellState.EXITED, {"rc": 0})],
    CellState.TIMEOUT: [(CellState.RUNNING, {}), (CellState.TIMEOUT, {})],
    CellState.CAP_REACHED: [(CellState.CAP_REACHED, {"reason": "deadline"})],
    CellState.INTERRUPTED: [(CellState.INTERRUPTED, {})],
    CellState.NOT_RUN: [(CellState.NOT_RUN, {"reason": "driver"})],
}
PAYLOAD = {
    CellState.EXITED: {"rc": 1},
    CellState.CAP_REACHED: {"reason": "size"},
    CellState.NOT_RUN: {"reason": "credential"},
}


def reach(state: CellState) -> RunLedger:
    led = one_cell()
    for to, kwargs in REACH[state]:
        led = led.transition(CELL, to, **kwargs)
    return led


class TransitionTests(unittest.TestCase):
    def test_every_pair_is_legal_exactly_when_the_table_says_so(self) -> None:
        for source in CellState:
            for target in CellState:
                legal = target in ledger.ALLOWED.get(source, frozenset())
                with self.subTest(f"{source.value} -> {target.value}"):
                    led = reach(source)
                    kwargs = PAYLOAD.get(target, {})
                    if legal:
                        self.assertIs(led.transition(CELL, target, **kwargs).entry(CELL).state, target)
                    else:
                        with self.assertRaises(LedgerError):
                            led.transition(CELL, target, **kwargs)

    def test_terminal_states_have_no_exit(self) -> None:
        for state in ledger.TERMINAL:
            self.assertNotIn(state, ledger.ALLOWED)

    def test_transition_returns_a_new_ledger(self) -> None:
        before = one_cell()
        after = before.transition(CELL, CellState.RUNNING)
        self.assertIs(before.entry(CELL).state, CellState.PENDING)
        self.assertIs(after.entry(CELL).state, CellState.RUNNING)


class PayloadTests(unittest.TestCase):
    def test_payload_rules(self) -> None:
        rows = [
            ("exited without rc", CellState.RUNNING, CellState.EXITED, {}),
            ("exited with bool rc", CellState.RUNNING, CellState.EXITED, {"rc": True}),
            ("timeout with rc", CellState.RUNNING, CellState.TIMEOUT, {"rc": 1}),
            ("not-run without reason", CellState.PENDING, CellState.NOT_RUN, {}),
            ("not-run unknown reason", CellState.PENDING, CellState.NOT_RUN, {"reason": "flaky"}),
            ("cap without reason", CellState.PENDING, CellState.CAP_REACHED, {}),
            ("cap with a not-run reason", CellState.PENDING, CellState.CAP_REACHED, {"reason": "driver"}),
            ("interrupted with reason", CellState.PENDING, CellState.INTERRUPTED, {"reason": "deadline"}),
            ("free-text detail", CellState.PENDING, CellState.NOT_RUN, {"reason": "credential", "detail": "key sk-123 bad"}),
            ("over-long detail", CellState.PENDING, CellState.NOT_RUN, {"reason": "credential", "detail": "a" * 65}),
        ]
        for name, source, target, kwargs in rows:
            with self.subTest(name):
                with self.assertRaises(LedgerError):
                    reach(source).transition(CELL, target, **kwargs)

    def test_not_run_is_never_pass(self) -> None:
        for reason in ledger.NotRunReason:
            led = one_cell().transition(CELL, CellState.NOT_RUN, reason=reason.value)
            self.assertIs(ledger.terminal_outcome(led.entry(CELL)), Outcome.NOT_RUN)

    def test_exited_needs_evidence_for_its_outcome(self) -> None:
        self.assertIsNone(ledger.terminal_outcome(reach(CellState.EXITED).entry(CELL)))


class CellIdTests(unittest.TestCase):
    def test_unsafe_ids_are_refused(self) -> None:
        for bad in ("../x", "a/b", ".hidden", "A-upper", "a b", "", "a..b", "x" * 201, "trailing-"):
            with self.subTest(bad):
                with self.assertRaises(LedgerError):
                    RunLedger.new(INPUTS, [spec(bad)])

    def test_duplicate_ids_are_refused(self) -> None:
        with self.assertRaises(LedgerError):
            RunLedger.new(INPUTS, [spec(), spec()])


class SerializationTests(unittest.TestCase):
    def test_round_trip(self) -> None:
        led = reach(CellState.EXITED)
        self.assertEqual(RunLedger.from_json(led.to_json()), led)

    def test_bytes_depend_only_on_content(self) -> None:
        self.assertEqual(reach(CellState.TIMEOUT).to_json(), reach(CellState.TIMEOUT).to_json())

    def test_a_file_carrying_an_illegal_payload_is_refused(self) -> None:
        doc = json.loads(reach(CellState.EXITED).to_json())
        doc["cells"][0]["rc"] = None
        with self.assertRaises(LedgerError):
            RunLedger.from_json(json.dumps(doc))

    def test_unknown_schema_is_refused(self) -> None:
        doc = json.loads(one_cell().to_json())
        doc["schema"] = "something-else/1"
        with self.assertRaises(LedgerError):
            RunLedger.from_json(json.dumps(doc))

    def test_truncated_file_is_refused(self) -> None:
        with self.assertRaises(LedgerError):
            RunLedger.from_json(one_cell().to_json()[:40])


def _set(path: tuple, value: object):
    def plant(doc: dict) -> None:
        node = doc
        for key in path[:-1]:
            node = node[key]
        node[path[-1]] = value
    return plant


def _drop(path: tuple):
    def plant(doc: dict) -> None:
        node = doc
        for key in path[:-1]:
            node = node[key]
        del node[path[-1]]
    return plant


# (row name, field the error must name, mutation of a valid EXITED doc)
TOKENS_DOC = {"input_tokens": 17, "output_tokens": 5, "reasoning_tokens": 0, "cache_read_billed": 3, "requests": 2}
IDENTITY = RunIdentity(commit="0123456789abcdef0123456789abcdef01234567", binary_sha256="c" * 64, seat_label="b")
IDENTITY_DOC = {"commit": IDENTITY.commit, "binary_sha256": IDENTITY.binary_sha256, "seat_label": "b"}

STRICT_ROWS = [
    ("schema absent", "schema", _drop(("schema",))),
    ("unknown top-level key", "run.json", _set(("extra",), 1)),
    ("run_stop absent", "run.json", _drop(("run_stop",))),
    ("run_stop is a number", "run_stop", _set(("run_stop",), 1)),
    ("run_stop outside its vocabulary", "run_stop", _set(("run_stop",), "deadline")),
    ("run_stop with a trailing newline", "run_stop", _set(("run_stop",), "run-size\n")),
    ("inputs is a list", "inputs", _set(("inputs",), [])),
    ("cells_sha256 is a number", "inputs.cells_sha256", _set(("inputs", "cells_sha256"), 7)),
    ("cells_sha256 is uppercase hex", "inputs.cells_sha256", _set(("inputs", "cells_sha256"), "A" * 64)),
    ("cells_sha256 is short", "inputs.cells_sha256", _set(("inputs", "cells_sha256"), "a" * 63)),
    ("models_sha256 is not hex", "inputs.models_sha256", _set(("inputs", "models_sha256"), "g" * 64)),
    ("models_sha256 is null", "inputs.models_sha256", _set(("inputs", "models_sha256"), None)),
    ("cases is a string", "inputs.cases", _set(("inputs", "cases"), "plain-turn-01")),
    ("cases holds a number", "inputs.cases", _set(("inputs", "cases"), [1])),
    ("unknown inputs key", "inputs", _set(("inputs", "extra"), "x")),
    ("harness absent", "inputs", _drop(("inputs", "harness"))),
    ("compiled_clients absent", "inputs", _drop(("inputs", "compiled_clients"))),
    ("models absent", "inputs", _drop(("inputs", "models"))),
    ("model_sources absent", "inputs", _drop(("inputs", "model_sources"))),
    ("image absent", "inputs", _drop(("inputs", "image"))),
    ("harness is null", "inputs.harness", _set(("inputs", "harness"), None)),
    ("harness key missing", "inputs.harness", _drop(("inputs", "harness", "as_of"))),
    ("unknown harness key", "inputs.harness", _set(("inputs", "harness", "extra"), "1.0")),
    ("harness version is a number", "inputs.harness", _set(("inputs", "harness", "claude"), 2)),
    ("harness version is empty", "inputs.harness.codex", _set(("inputs", "harness", "codex"), "")),
    ("harness version has a space", "inputs.harness.pi", _set(("inputs", "harness", "pi"), "1.0 beta")),
    ("hermes_commit is short", "inputs.harness.hermes_commit", _set(("inputs", "harness", "hermes_commit"), "0" * 39)),
    ("harness as_of is not a date", "inputs.harness.as_of", _set(("inputs", "harness", "as_of"), "2026-02-30")),
    ("compiled_clients is null", "inputs.compiled_clients", _set(("inputs", "compiled_clients"), None)),
    ("compiled_clients key missing", "inputs.compiled_clients", _drop(("inputs", "compiled_clients", "codex"))),
    ("compiled version is empty", "inputs.compiled_clients.claude",
     _set(("inputs", "compiled_clients", "claude"), "")),
    ("models is an object", "inputs.models", _set(("inputs", "models"), {})),
    ("models is empty", "inputs.models", _set(("inputs", "models"), [])),
    ("models row is a list", "inputs.models[0]", _set(("inputs", "models", 0), [])),
    ("models row column missing", "inputs.models[0]", _drop(("inputs", "models", 0, "family"))),
    ("unknown models row key", "inputs.models[0]", _set(("inputs", "models", 0, "extra"), "x")),
    ("models row column is a number", "inputs.models[0]", _set(("inputs", "models", 0, "tier"), 1)),
    ("models row column is empty", "inputs.models[1].nickname", _set(("inputs", "models", 1, "nickname"), "")),
    ("models row column holds a tab", "inputs.models[0].upstream", _set(("inputs", "models", 0, "upstream"), "a\tb")),
    ("models row lane fails the lane rule", "inputs.models[0].lane", _set(("inputs", "models", 0, "lane"), "../x")),
    ("models row tier outside its vocabulary", "inputs.models[1]: tier",
     _set(("inputs", "models", 1, "tier"), "retired")),
    ("models row thinking outside its vocabulary", "inputs.models[0]: thinking",
     _set(("inputs", "models", 0, "thinking"), "maybe")),
    ("models row family not a lowercase token", "inputs.models[0]: family",
     _set(("inputs", "models", 0, "family"), "GPT 6")),
    ("models lane with two primaries", "inputs.models: lane openai-responses: want exactly one primary",
     _set(("inputs", "models", 1, "tier"), "primary")),
    ("models lane with no primary", "inputs.models: lane openai-responses: want exactly one primary",
     _set(("inputs", "models", 0, "tier"), "extra")),
    ("model_sources state outside its vocabulary", "inputs.model_sources[0]: state",
     _set(("inputs", "model_sources", 0, "state"), "recent")),
    ("model_sources window outside its vocabulary", "inputs.model_sources[0]: window",
     _set(("inputs", "model_sources", 0, "window"), "forever")),
    ("model_sources hand row claims a lookup window", "inputs.model_sources[0]: a hand list",
     _set(("inputs", "model_sources", 0, "window"), "vendor-list")),
    ("model_sources refreshed row claims the hand window", "inputs.model_sources[0]: a refreshed list",
     _set(("inputs", "model_sources", 0, "state"), "refreshed")),
    ("model_sources as_of is not a date", "inputs.model_sources[0]: as_of",
     _set(("inputs", "model_sources", 0, "as_of"), "2026-02-30")),
    ("model_sources source is a URL", "inputs.model_sources[0]: source",
     _set(("inputs", "model_sources", 0, "source"), "https://example.com/models")),
    ("model_sources is empty", "inputs.model_sources", _set(("inputs", "model_sources"), [])),
    ("model_sources row column missing", "inputs.model_sources[0]", _drop(("inputs", "model_sources", 0, "window"))),
    ("model_sources lane has no models", "inputs.model_sources",
     _set(("inputs", "model_sources", 0, "lane"), "openai-compat.ollama")),
    ("model_sources lane twice", "inputs.model_sources",
     lambda d: d["inputs"]["model_sources"].append(dict(d["inputs"]["model_sources"][0]))),
    ("image is a number", "inputs.image", _set(("inputs", "image"), 7)),
    ("image is empty", "inputs.image", _set(("inputs", "image"), "")),
    ("image with a trailing newline", "inputs.image", _set(("inputs", "image"), "routectl-capture:default\n")),
    ("cells is an object", "cells", _set(("cells",), {"a": 1})),
    ("cell is a list", "cells[0]", _set(("cells", 0), [])),
    ("cell key missing", "cells[0]", _drop(("cells", 0, "driver"))),
    ("unknown cell key", "cells[0]", _set(("cells", 0, "extra"), 1)),
    ("id is a number", "cells[0].id", _set(("cells", 0, "id"), 5)),
    ("id is not a safe token", "cells[0].id", _set(("cells", 0, "id"), "../x")),
    ("driver is a number", "cells[0].driver", _set(("cells", 0, "driver"), 1)),
    ("expected_ingress is a list", "cells[0].expected_ingress", _set(("cells", 0, "expected_ingress"), ["a"])),
    ("lane is null", "cells[0].lane", _set(("cells", 0, "lane"), None)),
    ("connection_mode is a bool", "cells[0].connection_mode", _set(("cells", 0, "connection_mode"), True)),
    ("model is an object", "cells[0].model", _set(("cells", 0, "model"), {})),
    ("case is a number", "cells[0].case", _set(("cells", 0, "case"), 3)),
    ("providers is a string", "cells[0].providers", _set(("cells", 0, "providers"), "openai")),
    ("providers is an object", "cells[0].providers", _set(("cells", 0, "providers"), {"openai": 1})),
    ("providers holds a number", "cells[0].providers", _set(("cells", 0, "providers"), [1])),
    ("key_file is a number", "cells[0].key_file", _set(("cells", 0, "key_file"), 0)),
    ("key_file is a list", "cells[0].key_file", _set(("cells", 0, "key_file"), ["k"])),
    ("tier is unknown", "cells[0].tier", _set(("cells", 0, "tier"), "gold")),
    ("tier is the schema 1 name sweep", "cells[0].tier", _set(("cells", 0, "tier"), "sweep")),
    ("tier is the schema 1 name lane-default", "cells[0].tier", _set(("cells", 0, "tier"), "lane-default")),
    ("tier is a number", "cells[0].tier", _set(("cells", 0, "tier"), 1)),
    ("state is unknown", "cells[0].state", _set(("cells", 0, "state"), "DONE")),
    ("state is a list", "cells[0].state", _set(("cells", 0, "state"), ["EXITED"])),
    ("rc is a string", "cells[0].rc", _set(("cells", 0, "rc"), "0")),
    ("rc is a float", "cells[0].rc", _set(("cells", 0, "rc"), 0.0)),
    ("rc is a bool", "cells[0].rc", _set(("cells", 0, "rc"), False)),
    ("reason is a number", "cells[0].reason", _set(("cells", 0, "reason"), 1)),
    ("detail is a number", "cells[0].detail", _set(("cells", 0, "detail"), 1)),
    ("tokens key missing", "cells[0]", _drop(("cells", 0, "tokens"))),
    ("tokens is a list", "cells[0].tokens", _set(("cells", 0, "tokens"), [])),
    ("tokens field missing", "cells[0].tokens", _set(("cells", 0, "tokens"), {"input_tokens": 1})),
    ("unknown tokens key", "cells[0].tokens", _set(("cells", 0, "tokens"), dict(TOKENS_DOC, extra=1))),
    ("tokens value negative", "cells[0].tokens", _set(("cells", 0, "tokens"), dict(TOKENS_DOC, input_tokens=-1))),
    ("tokens value a bool", "cells[0].tokens", _set(("cells", 0, "tokens"), dict(TOKENS_DOC, output_tokens=True))),
    ("tokens value a string", "cells[0].tokens", _set(("cells", 0, "tokens"), dict(TOKENS_DOC, reasoning_tokens="1"))),
    ("tokens missing requests", "cells[0].tokens",
     _set(("cells", 0, "tokens"), {k: v for k, v in TOKENS_DOC.items() if k != "requests"})),
    ("requests null", "cells[0].tokens", _set(("cells", 0, "tokens"), dict(TOKENS_DOC, requests=None))),
    ("requests negative", "cells[0].tokens", _set(("cells", 0, "tokens"), dict(TOKENS_DOC, requests=-1))),
    ("identity absent", "run.json", _drop(("identity",))),
    ("identity is a list", "identity", _set(("identity",), [])),
    ("identity key missing", "identity", _drop(("identity", "seat_label"))),
    ("unknown identity key", "identity", _set(("identity", "extra"), 1)),
    ("commit is short", "identity.commit", _set(("identity", "commit"), "0" * 39)),
    ("commit is uppercase hex", "identity.commit", _set(("identity", "commit"), "A" * 40)),
    ("commit with a trailing newline", "identity.commit", _set(("identity", "commit"), "0" * 40 + "\n")),
    ("commit is null", "identity.commit", _set(("identity", "commit"), None)),
    ("binary_sha256 is a commit", "identity.binary_sha256", _set(("identity", "binary_sha256"), "0" * 40)),
    ("binary_sha256 is not hex", "identity.binary_sha256", _set(("identity", "binary_sha256"), "g" * 64)),
    ("seat_label is empty", "identity.seat_label", _set(("identity", "seat_label"), "")),
    ("seat_label has a slash", "identity.seat_label", _set(("identity", "seat_label"), "a/b")),
    ("seat_label is a number", "identity.seat_label", _set(("identity", "seat_label"), 1)),
    ("token_budgets absent", "run.json", _drop(("token_budgets",))),
    ("token_budgets is a list", "token_budgets", _set(("token_budgets",), [])),
    ("budget is zero", "token_budgets", _set(("token_budgets",), {"openai-compat.ollama": 0})),
    ("budget is negative", "token_budgets", _set(("token_budgets",), {"openai-compat.ollama": -5})),
    ("budget is a float", "token_budgets", _set(("token_budgets",), {"openai-compat.ollama": 1.5})),
    ("budget is a bool", "token_budgets", _set(("token_budgets",), {"openai-compat.ollama": True})),
    ("budget is a string", "token_budgets", _set(("token_budgets",), {"openai-compat.ollama": "10"})),
    ("budget lane fails the lane rule", "token_budgets", _set(("token_budgets",), {"../x": 10})),
]


NAME_FIELDS = ("driver", "lane", "case", "model", "expected_ingress", "connection_mode", "key_file")
HOSTILE = ("../x", "$(id)", "a/b", "")


class NameFieldTests(unittest.TestCase):
    """Fields that downstream code turns into paths, names or argv."""

    def doc(self) -> dict:
        return json.loads(reach(CellState.EXITED).to_json())

    def test_hostile_values_are_refused_naming_the_field(self) -> None:
        for field in NAME_FIELDS + ("providers",):
            for value in HOSTILE:
                with self.subTest(field=field, value=value):
                    doc = self.doc()
                    doc["cells"][0][field] = [value] if field == "providers" else value

                    with self.assertRaises(LedgerError) as caught:
                        RunLedger.from_json(json.dumps(doc))
                    self.assertIn(f"cells[0].{field}", str(caught.exception))

    def test_every_value_the_committed_matrix_produces_is_accepted(self) -> None:
        import matrix

        paths = matrix.Paths.from_root(os.path.abspath(os.path.join(WIRE_WATCH, "..", "..")))
        specs = matrix.expand(paths, matrix.load_rows(paths))
        led = RunLedger.new(INPUTS, specs)
        self.assertTrue(any(s.key_file for s in specs), "no committed row has a key file")

        self.assertEqual(RunLedger.from_json(led.to_json()), led)

    def test_matrix_uses_the_ledger_patterns(self) -> None:
        import matrix

        for name in ("DRIVER_RE", "LANE_RE", "KEY_FILE_RE", "TOKEN_RE", "CONNECTION_MODES"):
            with self.subTest(name):
                self.assertIs(getattr(matrix, name), getattr(ledger, name))


class TrailingNewlineTests(unittest.TestCase):
    """`$` matches before a final newline; every validator must refuse it."""

    def test_run_json_fields_with_a_trailing_newline_are_refused(self) -> None:
        def cell_field(field: str):
            return lambda d: d["cells"][0].__setitem__(field, d["cells"][0][field] + "\n")

        rows = [(f"cells[0].{f}", cell_field(f)) for f in ("id", "driver", "lane", "case", "model", "expected_ingress")]
        rows += [
            ("cells[0].providers", lambda d: d["cells"][0].__setitem__("providers", ["openai\n"])),
            ("cells[0].key_file", lambda d: d["cells"][0].__setitem__("key_file", "some-key\n")),
            ("inputs.cells_sha256", lambda d: d["inputs"].__setitem__("cells_sha256", "a" * 64 + "\n")),
            ("cells[0]", lambda d: d["cells"][0].update(state="NOT_RUN", rc=None, reason="credential", detail="missing\n")),
        ]
        for field, plant in rows:
            with self.subTest(field):
                doc = json.loads(reach(CellState.EXITED).to_json())
                plant(doc)

                with self.assertRaises(LedgerError) as caught:
                    RunLedger.from_json(json.dumps(doc))
                self.assertIn(field, str(caught.exception))

    def test_a_new_cell_id_with_a_trailing_newline_is_refused(self) -> None:
        with self.assertRaises(LedgerError):
            RunLedger.new(INPUTS, [spec(CELL + "\n")])

    def test_a_detail_with_a_trailing_newline_is_refused(self) -> None:
        with self.assertRaises(LedgerError):
            one_cell().transition(CELL, CellState.NOT_RUN, reason="credential", detail="missing\n")


def _every_recorded_value() -> ledger.RunInputs:
    """Recorded inputs holding every tier, thinking value and window, a hand
    lane and a refreshed lane per lookup window, and one lane over the
    extras cap."""
    lane_configs = ledger.lane_configs
    lookup_windows = sorted(lane_configs.WINDOWS - {lane_configs.HAND_WINDOW})
    lanes = [f"lane-{i}" for i in range(len(lookup_windows) + 1)]
    models = [ledger.ModelRow(lane, "first", "up-first", "primary", "fam", "yes") for lane in lanes]
    models += [
        ledger.ModelRow(lanes[0], f"extra-{i}", f"up-{i}", "extra", f"fam-{i}", "no")
        for i in range(lane_configs.MAX_EXTRAS_PER_LANE + 1)
    ]
    models.append(ledger.ModelRow(lanes[0], "shelved", "up-shelved", "listed", "fam", "no"))
    sources = [ledger.ModelSourceRow(lanes[0], "hand", "2026-10-15", "hand-picked", lane_configs.HAND_WINDOW)]
    sources += [
        ledger.ModelSourceRow(lane, "refreshed", "2026-12-01", "vendor.example list", window)
        for lane, window in zip(lanes[1:], lookup_windows)
    ]
    return replace(INPUTS, models=tuple(models), model_sources=tuple(sources))


class StrictParseTests(unittest.TestCase):
    def test_a_valid_document_parses(self) -> None:
        led = reach(CellState.EXITED)
        self.assertEqual(RunLedger.from_json(led.to_json()), led)

    def test_recorded_inputs_load_with_every_allowed_value_and_past_the_extras_cap(self) -> None:
        inputs = _every_recorded_value()
        led = RunLedger.new(inputs, [spec()])

        loaded = RunLedger.from_json(led.to_json())

        self.assertEqual(loaded, led)
        self.assertEqual({row.tier for row in inputs.models}, ledger.lane_configs.TIERS)
        self.assertEqual({row.thinking for row in inputs.models}, ledger.lane_configs.THINKING)
        self.assertEqual({row.window for row in inputs.model_sources}, ledger.lane_configs.WINDOWS)

    def test_each_malformed_field_is_refused_by_name(self) -> None:
        full = reach(CellState.EXITED).with_tokens(CELL, ledger.Tokens(**TOKENS_DOC)).with_identity(IDENTITY)
        full = full.with_token_budgets({"openai-compat.ollama": 1000})
        self.assertEqual(RunLedger.from_json(full.to_json()), full, "the unplanted document must load")
        for name, field, plant in STRICT_ROWS:
            with self.subTest(name):
                doc = json.loads(full.to_json())
                plant(doc)

                with self.assertRaises(LedgerError) as caught:
                    RunLedger.from_json(json.dumps(doc))
                self.assertIn(field, str(caught.exception))

    def test_duplicate_keys_and_non_finite_numbers_are_refused(self) -> None:
        text = reach(CellState.EXITED).to_json()
        rows = [
            ("duplicate top-level key", text.replace('"schema":', '"cells": [],\n  "schema":', 1), "duplicate key"),
            ("duplicate key in inputs", text.replace('"cases":', '"cases": [],\n    "cases":', 1), "duplicate key"),
            ("duplicate key in a cell", text.replace('"rc": 0', '"rc": 1, "rc": 0', 1), "duplicate key"),
            ("NaN rc", text.replace('"rc": 0', '"rc": NaN', 1), "non-finite number"),
            ("Infinity rc", text.replace('"rc": 0', '"rc": Infinity', 1), "non-finite number"),
            ("-Infinity rc", text.replace('"rc": 0', '"rc": -Infinity', 1), "non-finite number"),
        ]
        for name, planted, detail in rows:
            with self.subTest(name):
                self.assertNotEqual(planted, text, "the plant did not apply")
                with self.assertRaises(LedgerError) as caught:
                    RunLedger.from_json(planted)
                self.assertIn("document", str(caught.exception))
                self.assertIn(detail, str(caught.exception))

    def test_reason_outside_its_vocabulary_is_refused(self) -> None:
        doc = json.loads(reach(CellState.NOT_RUN).to_json())
        doc["cells"][0]["reason"] = "flaky"
        with self.assertRaises(LedgerError):
            RunLedger.from_json(json.dumps(doc))

    def test_a_document_that_is_not_an_object_is_refused(self) -> None:
        for text in ("[]", "null", '"x"', "1"):
            with self.subTest(text):
                with self.assertRaises(LedgerError) as caught:
                    RunLedger.from_json(text)
                self.assertIn("run.json", str(caught.exception))

    def test_deeply_nested_json_is_refused(self) -> None:
        with self.assertRaises(LedgerError):
            RunLedger.from_json("[" * 60_000)


class BoundStoppedTests(unittest.TestCase):
    def test_bound_stopped_by_state_and_stop_detail(self) -> None:
        running = reach(CellState.RUNNING)
        rows = [
            ("pending", reach(CellState.PENDING), False),
            ("running", running, False),
            ("exited", reach(CellState.EXITED), False),
            ("not run", reach(CellState.NOT_RUN), False),
            ("timeout", reach(CellState.TIMEOUT), True),
            ("cap reached", reach(CellState.CAP_REACHED), True),
            ("interrupted", reach(CellState.INTERRUPTED), True),
            ("exited 9 on its own", running.transition(CELL, CellState.EXITED, rc=9), False),
            ("exited 9 with an unrelated detail", running.transition(CELL, CellState.EXITED, rc=9, detail="other"), False),
        ]
        rows += [
            (f"exited 9 after a {d} stop", running.transition(CELL, CellState.EXITED, rc=9, detail=d), True)
            for d in sorted(ledger.STOP_DETAILS)
        ]
        for name, led, want in rows:
            with self.subTest(name):
                self.assertIs(ledger.bound_stopped(led.entry(CELL)), want)


class RunStopTests(unittest.TestCase):
    def test_a_new_ledger_has_no_run_stop(self) -> None:
        led = one_cell()
        self.assertIsNone(led.run_stop)
        self.assertIsNone(json.loads(led.to_json())["run_stop"])

    def test_run_stop_round_trips(self) -> None:
        led = reach(CellState.EXITED).with_run_stop(ledger.RunStop.RUN_SIZE)

        self.assertIs(led.run_stop, ledger.RunStop.RUN_SIZE)
        self.assertEqual(json.loads(led.to_json())["run_stop"], "run-size")
        self.assertEqual(RunLedger.from_json(led.to_json()), led)

    def test_run_stop_survives_a_later_transition(self) -> None:
        led = reach(CellState.RUNNING).with_run_stop(ledger.RunStop.RUN_SIZE).transition(CELL, CellState.EXITED, rc=0)
        self.assertIs(led.run_stop, ledger.RunStop.RUN_SIZE)

    def test_every_run_stop_round_trips_and_is_a_detail_shaped_token(self) -> None:
        self.assertEqual(
            {m.value for m in ledger.RunStop}, {"run-size", "leftover-containers", "sweep-failed"}
        )
        for member in ledger.RunStop:
            with self.subTest(member.value):
                self.assertRegex(member.value, ledger.DETAIL_RE)
                led = one_cell().with_run_stop(member)
                self.assertEqual(RunLedger.from_json(led.to_json()), led)

    def test_with_run_stop_refuses_anything_outside_the_vocabulary(self) -> None:
        with self.assertRaises(LedgerError):
            one_cell().with_run_stop("run-size")  # type: ignore[arg-type]


class TokensTests(unittest.TestCase):
    def test_an_exited_cell_round_trips_its_tokens(self) -> None:
        led = reach(CellState.EXITED).with_tokens(CELL, ledger.Tokens(**TOKENS_DOC))

        doc = json.loads(led.to_json())
        self.assertEqual(doc["cells"][0]["tokens"], TOKENS_DOC)
        self.assertEqual(RunLedger.from_json(led.to_json()), led)

    def test_only_an_exited_cell_carries_tokens(self) -> None:
        for state in CellState:
            if state is CellState.EXITED:
                continue
            with self.subTest(state.value):
                with self.assertRaises(LedgerError):
                    reach(state).with_tokens(CELL, ledger.Tokens(**TOKENS_DOC))
                doc = json.loads(reach(state).to_json())
                doc["cells"][0]["tokens"] = TOKENS_DOC
                with self.assertRaises(LedgerError) as caught:
                    RunLedger.from_json(json.dumps(doc))
                self.assertIn("cells[0].tokens", str(caught.exception))

    def test_tokens_from_totals_needs_every_field_as_a_count(self) -> None:
        self.assertEqual(ledger.tokens_from_totals(dict(TOKENS_DOC, ok=2)), ledger.Tokens(**TOKENS_DOC))
        self.assertEqual(ledger.tokens_from_totals(dict(TOKENS_DOC, requests=0)).requests, 0)
        rows = [
            ("field absent", {k: v for k, v in TOKENS_DOC.items() if k != "cache_read_billed"}),
            ("requests absent", {k: v for k, v in TOKENS_DOC.items() if k != "requests"}),
            ("requests a bool", dict(TOKENS_DOC, requests=True)),
            ("requests a string", dict(TOKENS_DOC, requests="2")),
            ("negative", dict(TOKENS_DOC, input_tokens=-1)),
            ("bool", dict(TOKENS_DOC, input_tokens=True)),
            ("float", dict(TOKENS_DOC, input_tokens=1.0)),
            ("null", dict(TOKENS_DOC, input_tokens=None)),
        ]
        for name, totals in rows:
            with self.subTest(name):
                self.assertIsNone(ledger.tokens_from_totals(totals))


class AtomicWriteTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.path = os.path.join(self._tmp.name, "run.json")
        ledger.write_atomic(self.path, one_cell())
        with open(self.path, "rb") as handle:
            self.before = handle.read()

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def temps(self) -> list:
        return [
            os.path.join(self._tmp.name, n)
            for n in sorted(os.listdir(self._tmp.name))
            if n != "run.json"
        ]

    def test_each_write_uses_its_own_temp_file(self) -> None:
        made = []
        real_mkstemp = tempfile.mkstemp

        def spy(*args, **kwargs):
            fd, name = real_mkstemp(*args, **kwargs)
            made.append(name)
            return fd, name

        with mock.patch.object(ledger.tempfile, "mkstemp", spy):
            ledger.write_atomic(self.path, reach(CellState.RUNNING))
            ledger.write_atomic(self.path, reach(CellState.TIMEOUT))

        self.assertEqual(len(set(made)), 2)
        self.assertEqual({os.path.dirname(n) for n in made}, {self._tmp.name})

    def test_a_stale_temp_of_the_old_fixed_name_is_not_reused(self) -> None:
        stale = os.path.join(self._tmp.name, ".run.json.tmp")
        os.symlink(os.path.join(self._tmp.name, "elsewhere"), stale)

        ledger.write_atomic(self.path, reach(CellState.RUNNING))

        self.assertFalse(os.path.exists(os.path.join(self._tmp.name, "elsewhere")))
        self.assertIs(ledger.load(self.path).entry(CELL).state, CellState.RUNNING)

    def test_a_failed_write_removes_its_temp_file(self) -> None:
        for name, target in (("fsync", "fsync"), ("rename", "replace"), ("write", "write")):
            with self.subTest(name):
                with mock.patch.object(ledger.os, target, side_effect=OSError("injected")):
                    with self.assertRaises(OSError):
                        ledger.write_atomic(self.path, reach(CellState.RUNNING))

                self.assertEqual(self.temps(), [])
                with open(self.path, "rb") as handle:
                    self.assertEqual(handle.read(), self.before)

    def test_the_directory_is_fsynced_after_the_rename(self) -> None:
        calls = []
        real_replace, real_fsync = os.replace, os.fsync

        def on_replace(*args):
            calls.append("replace")
            return real_replace(*args)

        def on_fsync(fd):
            calls.append("fsync-dir" if os.path.isdir(f"/proc/self/fd/{fd}") else "fsync-file")
            return real_fsync(fd)

        if not os.path.isdir("/proc/self/fd"):
            self.skipTest("no /proc/self/fd")
        with mock.patch.object(ledger.os, "replace", on_replace), mock.patch.object(ledger.os, "fsync", on_fsync):
            ledger.write_atomic(self.path, reach(CellState.RUNNING))

        self.assertEqual(calls, ["fsync-file", "replace", "fsync-dir"])

    def test_a_write_replaces_the_file(self) -> None:
        ledger.write_atomic(self.path, reach(CellState.RUNNING))
        self.assertIs(ledger.load(self.path).entry(CELL).state, CellState.RUNNING)

    def test_failure_before_rename_leaves_the_previous_file(self) -> None:
        with mock.patch.object(ledger.os, "replace", side_effect=OSError("injected")):
            with self.assertRaises(OSError):
                ledger.write_atomic(self.path, reach(CellState.RUNNING))
        with open(self.path, "rb") as handle:
            self.assertEqual(handle.read(), self.before)

    def test_process_death_between_temp_write_and_rename_leaves_the_previous_file(self) -> None:
        child = (
            "import os, sys\n"
            "sys.path.insert(0, sys.argv[1])\n"
            "import ledger\n"
            "def die(*_a, **_k):\n"
            "    os._exit(9)\n"
            "ledger.os.replace = die\n"
            "led = ledger.load(sys.argv[2])\n"
            "cell = led.entries[0].spec.id\n"
            "ledger.write_atomic(sys.argv[2], led.transition(cell, ledger.CellState.RUNNING))\n"
        )
        proc = subprocess.run([sys.executable, "-I", "-c", child, WIRE_WATCH, self.path])

        self.assertEqual(proc.returncode, 9)
        temps = self.temps()
        self.assertEqual(len(temps), 1, "the temp file was never written, so nothing was injected")
        self.assertIs(ledger.load(temps[0]).entry(CELL).state, CellState.RUNNING)
        with open(self.path, "rb") as handle:
            self.assertEqual(handle.read(), self.before)
        self.assertIs(ledger.load(self.path).entry(CELL).state, CellState.PENDING)


def full_ledger() -> RunLedger:
    """Every addition since schema 1 set: identity, budgets, the cell time limit,
    requests, and a NOT_RUN(token-budget) cell."""
    second = spec("codex.openai-responses.base-url.fixture-codex.plain-turn-02")
    led = RunLedger.new(INPUTS, [spec(), second])
    led = led.transition(CELL, CellState.RUNNING).transition(CELL, CellState.EXITED, rc=0)
    led = led.with_tokens(CELL, ledger.Tokens(**TOKENS_DOC))
    led = led.transition(second.id, CellState.NOT_RUN, reason="token-budget", detail="budget-reached")
    led = led.with_identity(IDENTITY).with_cell_timeout(45)
    return led.with_token_budgets({"openai-responses": 40, "openai-compat.ollama": 7})


def read_sample(path: str = SCHEMA1_SAMPLE) -> str:
    with open(path, encoding="utf-8") as handle:
        return handle.read()


class WrittenSchemaTests(unittest.TestCase):
    def test_a_full_ledger_survives_load_and_redump_byte_for_byte(self) -> None:
        text = full_ledger().to_json()

        loaded = RunLedger.from_json(text)

        self.assertEqual(loaded.to_json(), text)
        self.assertEqual(loaded.schema_version, 3)
        self.assertEqual(loaded.identity, IDENTITY)
        self.assertEqual(dict(loaded.token_budgets), {"openai-responses": 40, "openai-compat.ollama": 7})
        self.assertEqual(loaded.entry(CELL).tokens.requests, 2)
        self.assertEqual(loaded.entries[1].reason, "token-budget")
        self.assertEqual(loaded.cell_timeout_s, 45)

    def test_written_document_carries_the_top_level_fields(self) -> None:
        doc = json.loads(full_ledger().to_json())

        self.assertEqual(doc["schema"], "routectl-wire-watch-run/3")
        self.assertEqual(doc["identity"], IDENTITY_DOC)
        self.assertEqual(doc["token_budgets"], {"openai-compat.ollama": 7, "openai-responses": 40})
        self.assertEqual(doc["cells"][0]["tokens"]["requests"], 2)

    def test_a_ledger_with_no_identity_or_budget_writes_null_and_an_empty_object(self) -> None:
        doc = json.loads(one_cell().to_json())

        self.assertIsNone(doc["identity"])
        self.assertEqual(doc["token_budgets"], {})
        loaded = RunLedger.from_json(one_cell().to_json())
        self.assertIsNone(loaded.identity)
        self.assertEqual(dict(loaded.token_budgets), {})

    def test_a_default_seat_identity_round_trips_a_null_label(self) -> None:
        identity = RunIdentity(commit=IDENTITY.commit, binary_sha256=IDENTITY.binary_sha256, seat_label=None)
        led = one_cell().with_identity(identity)

        self.assertEqual(json.loads(led.to_json())["identity"]["seat_label"], None)
        self.assertEqual(RunLedger.from_json(led.to_json()).identity, identity)

    def test_the_setters_refuse_what_from_json_refuses(self) -> None:
        rows = [
            ("short commit", lambda: one_cell().with_identity(RunIdentity("0" * 39, "c" * 64, None))),
            ("bad hash", lambda: one_cell().with_identity(RunIdentity("0" * 40, "C" * 64, None))),
            ("bad label", lambda: one_cell().with_identity(RunIdentity("0" * 40, "c" * 64, "a b"))),
            ("not an identity", lambda: one_cell().with_identity(IDENTITY_DOC)),
            ("zero budget", lambda: one_cell().with_token_budgets({"openai-responses": 0})),
            ("bad lane", lambda: one_cell().with_token_budgets({"Open AI": 1})),
            ("requests negative", lambda: reach(CellState.EXITED).with_tokens(
                CELL, ledger.Tokens(**dict(TOKENS_DOC, requests=-1)))),
            ("requests unknown", lambda: reach(CellState.EXITED).with_tokens(
                CELL, ledger.Tokens(**dict(TOKENS_DOC, requests=None)))),
        ]
        for name, call in rows:
            with self.subTest(name):
                with self.assertRaises(LedgerError):
                    call()

    def test_token_budget_is_a_not_run_reason(self) -> None:
        led = one_cell().transition(CELL, CellState.NOT_RUN, reason="token-budget", detail="lane-use-unknown")

        self.assertEqual(ledger.terminal_outcome(led.entry(CELL)), Outcome.NOT_RUN)

    def test_held_is_a_not_run_reason_that_round_trips_with_its_detail(self) -> None:
        led = one_cell().transition(CELL, CellState.NOT_RUN, reason="held", detail="account-on-hold")

        loaded = RunLedger.from_json(led.to_json())

        self.assertEqual(loaded, led)
        self.assertEqual((loaded.entry(CELL).reason, loaded.entry(CELL).detail), ("held", "account-on-hold"))
        self.assertEqual(ledger.terminal_outcome(loaded.entry(CELL)), Outcome.NOT_RUN)


class CellTimeoutTests(unittest.TestCase):
    """The top-level cell_timeout_s."""

    def test_a_whole_limit_is_written_as_an_integer_and_round_trips(self) -> None:
        led = one_cell().with_cell_timeout(600.0)

        text = led.to_json()

        self.assertEqual(json.loads(text)["cell_timeout_s"], 600)
        self.assertIn('"cell_timeout_s": 600,', text)
        loaded = RunLedger.from_json(text)
        self.assertEqual(loaded.cell_timeout_s, 600)
        self.assertEqual(loaded.to_json(), text)

    def test_a_fractional_limit_round_trips(self) -> None:
        text = one_cell().with_cell_timeout(1.5).to_json()

        self.assertEqual(RunLedger.from_json(text).cell_timeout_s, 1.5)

    def test_an_unset_limit_writes_null_and_loads_as_none(self) -> None:
        text = one_cell().to_json()

        self.assertIsNone(json.loads(text)["cell_timeout_s"])
        self.assertIsNone(RunLedger.from_json(text).cell_timeout_s)

    def test_from_json_refuses_a_missing_or_malformed_limit(self) -> None:
        good = json.loads(one_cell().with_cell_timeout(600).to_json())
        RunLedger.from_json(json.dumps(good))
        rows = [
            ("absent", lambda doc: doc.pop("cell_timeout_s")),
            ("zero", lambda doc: doc.update(cell_timeout_s=0)),
            ("negative", lambda doc: doc.update(cell_timeout_s=-5)),
            ("true", lambda doc: doc.update(cell_timeout_s=True)),
            ("a string", lambda doc: doc.update(cell_timeout_s="600")),
            ("a whole float", lambda doc: doc.update(cell_timeout_s=600.0)),
            ("a list", lambda doc: doc.update(cell_timeout_s=[600])),
        ]
        for name, plant in rows:
            with self.subTest(name):
                doc = json.loads(json.dumps(good))
                plant(doc)

                with self.assertRaises(LedgerError) as caught:
                    RunLedger.from_json(json.dumps(doc))
                self.assertIn("cell_timeout_s", str(caught.exception))


    def test_with_cell_timeout_refuses_what_from_json_refuses(self) -> None:
        for name, value in (("zero", 0), ("negative", -1.0), ("true", True), ("a string", "600"),
                            ("infinite", float("inf")), ("nan", float("nan")), ("none", None)):
            with self.subTest(name):
                with self.assertRaises(LedgerError) as caught:
                    one_cell().with_cell_timeout(value)  # type: ignore[arg-type]
                self.assertIn("cell_timeout_s", str(caught.exception))


class InputsTests(unittest.TestCase):
    """What `inputs` records beside the table digests."""

    def test_the_written_inputs_hold_every_recorded_field(self) -> None:
        led = one_cell().with_image("routectl-capture:claude2.0.0_codex0.100.0")

        inputs = json.loads(led.to_json())["inputs"]

        self.assertEqual(inputs["harness"], {
            "claude": "2.0.0", "codex": "0.100.0", "pi": "0.50.0", "hermes": "v2026.1.1",
            "hermes_commit": "0123456789abcdef0123456789abcdef01234567", "as_of": "2026-11-30",
        })
        self.assertEqual(inputs["compiled_clients"], {"claude": "2.0.0", "codex": "0.100.0"})
        self.assertEqual([row["tier"] for row in inputs["models"]], ["primary", "listed"])
        self.assertEqual(inputs["models"][1], {
            "lane": "openai-responses", "nickname": "fixture-listed", "upstream": "gpt-listed",
            "tier": "listed", "family": "gpt", "thinking": "no",
        })
        self.assertEqual(inputs["model_sources"], [{
            "lane": "openai-responses", "state": "hand", "as_of": "2026-10-15",
            "source": "hand-picked in lane config", "window": "hand-unverified",
        }])
        self.assertEqual(inputs["image"], "routectl-capture:claude2.0.0_codex0.100.0")
        self.assertEqual(RunLedger.from_json(led.to_json()), led)

    def test_a_null_image_round_trips(self) -> None:
        text = one_cell().to_json()

        self.assertIsNone(json.loads(text)["inputs"]["image"])
        self.assertIsNone(RunLedger.from_json(text).inputs.image)
        self.assertEqual(RunLedger.from_json(text).to_json(), text)

    def test_an_unknown_compiled_version_round_trips(self) -> None:
        compiled = ledger.CompiledClients(claude="unknown", codex="0.100.0")
        led = RunLedger.new(replace(INPUTS, compiled_clients=compiled), [spec()])

        self.assertEqual(RunLedger.from_json(led.to_json()).inputs.compiled_clients, compiled)

    def test_with_image_refuses_what_from_json_refuses(self) -> None:
        for name, image in (("null", None), ("empty", ""), ("a space", "a b"), ("a number", 7)):
            with self.subTest(name):
                with self.assertRaises(LedgerError) as caught:
                    one_cell().with_image(image)
                self.assertIn("inputs.image", str(caught.exception))

    def test_a_ledger_without_the_recorded_inputs_is_not_written(self) -> None:
        rows = [
            ("harness", replace(INPUTS, harness=None)),
            ("compiled_clients", replace(INPUTS, compiled_clients=None)),
            ("models", replace(INPUTS, models=None)),
            ("model_sources", replace(INPUTS, model_sources=None)),
            ("only", replace(INPUTS, only=None)),
            ("case_files", replace(INPUTS, case_files=None)),
            ("lane_configs", replace(INPUTS, lane_configs=None)),
        ]
        for field, inputs in rows:
            with self.subTest(field):
                with self.assertRaises(LedgerError) as caught:
                    RunLedger.new(inputs, [spec()]).to_json()
                self.assertIn(f"inputs.{field}", str(caught.exception))


class Schema1Tests(unittest.TestCase):
    def test_the_recorded_schema_1_run_loads_as_version_1(self) -> None:
        loaded = RunLedger.from_json(read_sample())

        self.assertEqual(loaded.schema_version, 1)
        self.assertIsNone(loaded.identity)
        recorded = (loaded.inputs.harness, loaded.inputs.compiled_clients, loaded.inputs.models,
                    loaded.inputs.model_sources, loaded.inputs.image, loaded.inputs.only,
                    loaded.inputs.case_files, loaded.inputs.lane_configs)
        self.assertEqual(recorded, (None,) * 8)
        self.assertEqual(dict(loaded.token_budgets), {})
        self.assertIsNone(loaded.cell_timeout_s)
        with_tokens = [e.tokens for e in loaded.entries if e.tokens is not None]
        self.assertTrue(with_tokens, "the sample must hold a cell with tokens")
        self.assertEqual(with_tokens[0].input_tokens, 17)
        self.assertTrue(all(t.requests is None for t in with_tokens))

    def test_the_schema_1_tier_names_load_as_their_current_tiers(self) -> None:
        raw_tiers = [c["tier"] for c in json.loads(read_sample())["cells"]]
        v1_names = {"sweep": ModelTier.EXTRA, "lane-default": ModelTier.PRIMARY}
        self.assertEqual(set(raw_tiers), set(v1_names), "the sample must hold a cell with each schema 1 tier name")

        loaded = RunLedger.from_json(read_sample())

        self.assertEqual([e.spec.tier for e in loaded.entries], [v1_names[t] for t in raw_tiers])

    def test_an_extra_cell_round_trips(self) -> None:
        led = RunLedger.new(INPUTS, [replace(spec(), tier=ModelTier.EXTRA)])

        doc = json.loads(led.to_json())

        self.assertEqual(doc["cells"][0]["tier"], "extra")
        self.assertEqual(RunLedger.from_json(led.to_json()), led)

    def test_a_schema_1_ledger_is_not_written_back(self) -> None:
        with self.assertRaises(LedgerError):
            RunLedger.from_json(read_sample()).to_json()

    def test_schema_1_refuses_the_schema_2_fields(self) -> None:
        tokens_cell = next(i for i, c in enumerate(json.loads(read_sample())["cells"]) if c["tokens"] is not None)
        rows = [
            ("tokens carrying requests", f"cells[{tokens_cell}].tokens",
             lambda doc: doc["cells"][tokens_cell]["tokens"].update(requests=2)),
            ("identity present", "run.json", lambda doc: doc.update(identity=IDENTITY_DOC)),
            ("identity null", "run.json", lambda doc: doc.update(identity=None)),
            ("token_budgets present", "run.json", lambda doc: doc.update(token_budgets={})),
            ("cell_timeout_s present", "run.json", lambda doc: doc.update(cell_timeout_s=600)),
            ("inputs.harness present", "inputs", lambda doc: doc["inputs"].update(harness={})),
            ("inputs.image present", "inputs", lambda doc: doc["inputs"].update(image=None)),
            ("inputs.only present", "inputs", lambda doc: doc["inputs"].update(only=[])),
            ("token-budget reason", "cells[2]", lambda doc: doc["cells"][2].update(reason="token-budget")),
            ("held reason", "cells[2]", lambda doc: doc["cells"][2].update(reason="held")),
        ]
        for name, field, plant in rows:
            with self.subTest(name):
                doc = json.loads(read_sample())
                plant(doc)

                with self.assertRaises(LedgerError) as caught:
                    RunLedger.from_json(json.dumps(doc))
                self.assertIn(field, str(caught.exception))


class Schema2Tests(unittest.TestCase):
    """testdata/run-schema2.json is what the last ledger that wrote schema 2
    wrote for these cells, byte for byte."""

    def test_it_loads_with_its_own_facts_and_the_later_ones_unknown(self) -> None:
        loaded = RunLedger.from_json(read_sample(SCHEMA2_SAMPLE))

        self.assertEqual(loaded.schema_version, 2)
        self.assertEqual(loaded.identity.commit, IDENTITY.commit)
        self.assertEqual(loaded.cell_timeout_s, 600)
        self.assertEqual(dict(loaded.token_budgets), {"openai-responses": 40})
        self.assertEqual(loaded.inputs.harness, inputs_fixture.HARNESS)
        self.assertEqual(loaded.inputs.models, inputs_fixture.MODELS)
        self.assertEqual(loaded.inputs.image, "routectl-capture:default")
        self.assertEqual([(e.state.value, e.reason) for e in loaded.entries],
                         [("EXITED", None), ("NOT_RUN", "token-budget"), ("NOT_RUN", "held")])
        self.assertEqual(loaded.entries[0].tokens.requests, 2)
        later = (loaded.inputs.only, loaded.inputs.case_files, loaded.inputs.lane_configs)
        self.assertEqual(later, (None,) * 3)

    def test_it_is_not_written_back(self) -> None:
        with self.assertRaises(LedgerError) as caught:
            RunLedger.from_json(read_sample(SCHEMA2_SAMPLE)).to_json()
        self.assertIn("schema 2", str(caught.exception))

    def test_it_differs_from_a_written_file_only_by_the_three_inputs(self) -> None:
        earlier, now = json.loads(read_sample(SCHEMA2_SAMPLE)), json.loads(full_ledger().to_json())

        self.assertEqual(set(now), set(earlier))
        self.assertEqual(set(now["inputs"]) - set(earlier["inputs"]), {"only", "case_files", "lane_configs"})
        self.assertEqual(set(earlier["inputs"]) - set(now["inputs"]), set())
        self.assertEqual(set(now["cells"][0]), set(earlier["cells"][0]))

    def test_the_later_inputs_are_refused_in_schema_2_and_required_in_schema_3(self) -> None:
        now = json.loads(full_ledger().to_json())
        for key in ("only", "case_files", "lane_configs"):
            with self.subTest(key):
                earlier, without = json.loads(read_sample(SCHEMA2_SAMPLE)), json.loads(json.dumps(now))
                earlier["inputs"][key] = now["inputs"][key]
                del without["inputs"][key]

                for doc, said in ((earlier, f"unexpected ['{key}']"), (without, f"missing ['{key}']")):
                    with self.assertRaises(LedgerError) as caught:
                        RunLedger.from_json(json.dumps(doc))
                    self.assertIn(said, str(caught.exception))


class UsedFilesTests(unittest.TestCase):
    """inputs.only, inputs.case_files and inputs.lane_configs."""

    def test_a_full_run_writes_an_empty_list_and_an_only_run_its_globs(self) -> None:
        globs = ("codex.*.plain-turn-01", "[!p]*.anthropic-api.front-proxy.?ront-proxy.*")

        full, some = one_cell(), one_cell().with_only(globs)

        self.assertEqual(json.loads(full.to_json())["inputs"]["only"], [])
        self.assertEqual(json.loads(some.to_json())["inputs"]["only"], list(globs))
        self.assertEqual(RunLedger.from_json(some.to_json()), some)
        self.assertEqual(replace(some, inputs=replace(some.inputs, only=())), full)

    def test_the_digests_are_written_by_file_name_and_round_trip(self) -> None:
        files = {"thinking-01.json": "1" * 64, "effort-01.json": "2" * 64}
        configs = {"anthropic-api.front-proxy.toml": "3" * 64, "openai-responses.toml": "4" * 64}
        led = RunLedger.new(replace(INPUTS, case_files=files, lane_configs=configs), [spec()])

        inputs = json.loads(led.to_json())["inputs"]

        self.assertEqual((inputs["case_files"], inputs["lane_configs"]), (files, configs))
        self.assertEqual(RunLedger.from_json(led.to_json()), led)

    def test_with_only_refuses_what_from_json_refuses(self) -> None:
        for name, globs in (("empty glob", [""]), ("a newline", ["a*\n"]), ("a number", [7])):
            with self.subTest(name):
                with self.assertRaises(LedgerError) as caught:
                    one_cell().with_only(globs)  # type: ignore[arg-type]
                self.assertIn("only", str(caught.exception))
                doc = json.loads(one_cell().to_json())
                doc["inputs"]["only"] = globs
                with self.assertRaises(LedgerError) as caught:
                    RunLedger.from_json(json.dumps(doc))
                self.assertIn("inputs.only", str(caught.exception))

    def test_from_json_refuses_a_malformed_value(self) -> None:
        rows = [
            ("only null", "only", None),
            ("only a string", "only", "codex.*"),
            ("case_files null", "case_files", None),
            ("case_files empty", "case_files", {}),
            ("case_files a list", "case_files", ["plain-turn-01.json"]),
            ("a case path", "case_files", {"cases/plain-turn-01.json": "d" * 64}),
            ("a case without its suffix", "case_files", {"plain-turn-01": "d" * 64}),
            ("a short digest", "case_files", {"plain-turn-01.json": "d" * 63}),
            ("content for a digest", "case_files", {"plain-turn-01.json": {"turns": []}}),
            ("lane_configs null", "lane_configs", None),
            ("lane_configs empty", "lane_configs", {}),
            ("a config with a case suffix", "lane_configs", {"openai-responses.json": "e" * 64}),
            ("an uppercase digest", "lane_configs", {"openai-responses.toml": "E" * 64}),
        ]
        RunLedger.from_json(one_cell().to_json())
        for name, key, value in rows:
            with self.subTest(name):
                doc = json.loads(one_cell().to_json())
                doc["inputs"][key] = value

                with self.assertRaises(LedgerError) as caught:
                    RunLedger.from_json(json.dumps(doc))
                self.assertIn(f"inputs.{key}", str(caught.exception))


if __name__ == "__main__":
    unittest.main()
