"""matrix.py: cells.tsv validation, expansion, and preflight.

Every test runs against a throwaway copy of the COMMITTED inputs
(cells.tsv, models.tsv, lane configs, cases, drivers, ingress vocabulary),
so the real denominator is what is validated and counted, and a planted
defect is applied to the copy only.
"""

import csv
import io
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from collections import Counter
from dataclasses import asdict, replace
from typing import Dict, Optional, Set, Tuple
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
WIRE_WATCH = os.path.dirname(HERE)
REPO = os.path.abspath(os.path.join(WIRE_WATCH, "..", ".."))
MATRIX = os.path.join(WIRE_WATCH, "matrix.py")
sys.path.insert(0, WIRE_WATCH)

import inputs_fixture  # noqa: E402
import ledger  # noqa: E402
import matrix  # noqa: E402
from ledger import CELL_ID_MAX, CELL_ID_RE, CellState, ModelTier, Outcome  # noqa: E402

PAID_LANES_TSV = "paid_lanes.tsv"
PLANTED_KEY = "PLANTEDKEYVALUE-7f3a9c1e5b2d8046-do-not-echo"


def copy_inputs(root: str) -> matrix.Paths:
    real = matrix.Paths.from_root(REPO)
    paths = matrix.Paths.from_root(root)
    os.makedirs(os.path.dirname(paths.cells_tsv))
    inputs_fixture.copy_recorded_sources(REPO, root)
    shutil.copy(real.cells_tsv, paths.cells_tsv)
    shutil.copy(real.models_tsv, paths.models_tsv)
    shutil.copy(real.model_sources_tsv, paths.model_sources_tsv)
    shutil.copy(real.held_lanes_tsv, paths.held_lanes_tsv)
    shutil.copy(os.path.join(WIRE_WATCH, PAID_LANES_TSV), os.path.join(os.path.dirname(paths.cells_tsv), PAID_LANES_TSV))
    shutil.copytree(real.config_dir, paths.config_dir, ignore=shutil.ignore_patterns("*.sh", "*.py"))
    shutil.copytree(real.cases_dir, paths.cases_dir)
    os.makedirs(os.path.dirname(paths.ingress_kinds_sh))
    shutil.copy(real.ingress_kinds_sh, paths.ingress_kinds_sh)
    for name in os.listdir(real.drivers_dir):
        if name.endswith(".sh"):
            shutil.copy2(os.path.join(real.drivers_dir, name), os.path.join(paths.drivers_dir, name))
    return paths


def data_rows(path: str) -> list:
    with open(path, encoding="utf-8") as handle:
        lines = [line for line in handle if not line.startswith("#") and line.strip()]
    return list(csv.DictReader(io.StringIO("".join(lines)), delimiter="\t"))


def write_keys(key_dir: str, names: set, mode: int = 0o600) -> None:
    os.makedirs(key_dir, exist_ok=True)
    for name in names:
        path = os.path.join(key_dir, name)
        with open(path, "w", encoding="utf-8") as handle:
            handle.write(PLANTED_KEY + "\n")
        os.chmod(path, mode)


class MatrixTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = os.path.join(self._tmp.name, "repo")
        self.paths = copy_inputs(self.root)
        self.key_dir = os.path.join(self._tmp.name, "keys")
        self.key_names = {r["key_file"] for r in data_rows(self.paths.cells_tsv) if r["key_file"] != "-"}
        write_keys(self.key_dir, self.key_names)
        os.chmod(self.key_dir, 0o700)

    def tearDown(self) -> None:
        for dirpath, _, files in os.walk(self.key_dir):
            for name in files:
                os.chmod(os.path.join(dirpath, name), 0o600)
        self._tmp.cleanup()

    def edit_cells(self, line_no: int, **changes: str) -> None:
        """Change fields of the line_no-th DATA row (1-based)."""
        with open(self.paths.cells_tsv, encoding="utf-8") as handle:
            lines = handle.read().split("\n")
        data = [i for i, line in enumerate(lines) if line and not line.startswith("#")]
        header = lines[data[0]].split("\t")
        target = data[line_no]
        fields = dict(zip(header, lines[target].split("\t")))
        fields.update(changes)
        lines[target] = "\t".join(fields[c] for c in header)
        with open(self.paths.cells_tsv, "w", encoding="utf-8") as handle:
            handle.write("\n".join(lines))
        self.edited_line = target + 1

    def data_row(self, driver: str, lane: str) -> int:
        """The 1-based DATA row number of the committed (driver, lane) row."""
        rows = data_rows(self.paths.cells_tsv)
        return next(i for i, r in enumerate(rows, start=1) if (r["driver"], r["lane"]) == (driver, lane))

    def refusals(self) -> tuple:
        with self.assertRaises(matrix.MatrixError) as caught:
            matrix.load_rows(self.paths)
        return caught.exception.failures


class CommittedRowsTests(MatrixTestCase):
    def test_every_committed_row_validates(self) -> None:
        rows = matrix.load_rows(self.paths)
        self.assertEqual(len(rows), len(data_rows(self.paths.cells_tsv)))

    def test_the_cli_validates_the_real_tree(self) -> None:
        proc = subprocess.run([sys.executable, "-I", MATRIX, "validate", "--root", REPO], capture_output=True, text=True)
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)

    def test_every_harness_ingress_pairing_has_a_row(self) -> None:
        drivers = {name for name in os.listdir(self.paths.drivers_dir) if name.endswith(".sh")}
        drivers.discard("external-agent-cli.sh")
        self.assertEqual({r.driver for r in matrix.load_rows(self.paths)}, drivers)

    def test_each_vendor_set_lane_runs_the_vendor_set(self) -> None:
        rows = matrix.load_rows(self.paths)
        for lane in ("openai-compat.ollama", OPENCODE_LANE, NIM_LANE, OPENROUTER_LANE, OPENROUTER_PAID_LANE):
            with self.subTest(lane):
                self.assertEqual(sorted(r.driver for r in rows if r.lane == lane), sorted(VENDOR_SET))

    def test_the_deepseek_lanes_run_depth_on_chat_and_the_vendor_set_on_messages(self) -> None:
        rows = matrix.load_rows(self.paths)
        drivers = {lane: sorted(r.driver for r in rows if r.lane == lane) for lane in DEEPSEEK_LANES}

        self.assertEqual(drivers["openai-compat.deepseek"], sorted(r.driver for r in rows if r.lane == "anthropic-api"))
        self.assertEqual(drivers["anthropic-api.deepseek"], sorted(VENDOR_SET))

    def test_the_openrouter_lanes_run_free_ids_and_one_paid_primary(self) -> None:
        models = data_rows(self.paths.models_tsv)
        free = [m for m in models if m["lane"] == OPENROUTER_LANE and m["tier"] != "listed"]
        paid = [(m["tier"], m["upstream"].endswith(":free")) for m in models if m["lane"] == OPENROUTER_PAID_LANE]

        self.assertGreater(len(free), 0)
        self.assertTrue(all(m["upstream"].endswith(":free") for m in free), free)
        self.assertEqual(paid, [("primary", False)])

    def test_each_lane_rows_are_contiguous(self) -> None:
        lanes = [r.lane for r in matrix.load_rows(self.paths)]
        runs = [lane for i, lane in enumerate(lanes) if i == 0 or lanes[i - 1] != lane]
        self.assertEqual(len(runs), len(set(lanes)), runs)


RUN_CAPTURE = os.path.join(REPO, "scripts", "container", "run_capture.sh")
BEDROCK_LANES = {"bedrock-invoke", "bedrock-converse", "bedrock-mantle"}
VENDOR_SET = ("claude-code-print.sh", "codex.sh", "hermes-chat.sh")
DEEPSEEK_LANES = {"openai-compat.deepseek", "anthropic-api.deepseek"}
OPENCODE_LANE = "openai-compat.opencode"
NIM_LANE = "openai-compat.nim"
OPENROUTER_LANE = "openai-compat.openrouter"
OPENROUTER_PAID_LANE = "openai-compat.openrouter-paid"
GEMINI_LANE = "gemini-cloud-code"
NON_BEDROCK_LANES = {
    "anthropic-api",
    "anthropic-api.front-proxy",
    "openai-responses",
    "openai-compat.ollama",
    "openai-compat.deepseek",
    "anthropic-api.deepseek",
    OPENCODE_LANE,
    NIM_LANE,
    OPENROUTER_LANE,
    OPENROUTER_PAID_LANE,
    GEMINI_LANE,
}


class AwsProfileLaneTests(MatrixTestCase):
    """The Bedrock lanes sign with the AWS profile run_capture.sh writes."""

    def wrapper_profile(self) -> str:
        with open(RUN_CAPTURE, encoding="utf-8") as handle:
            found = re.findall(r'^CELL_AWS_PROFILE="([^"]+)"$', handle.read(), re.MULTILINE)
        self.assertEqual(len(found), 1, "run_capture.sh must spell CELL_AWS_PROFILE exactly once")
        return found[0]

    def test_every_bedrock_lane_references_the_wrapper_profile_only(self) -> None:
        want = self.wrapper_profile()
        lanes = matrix.bedrock_lanes(self.paths)
        self.assertEqual(lanes, BEDROCK_LANES)
        for lane in sorted(lanes):
            with self.subTest(lane=lane):
                with open(os.path.join(self.paths.config_dir, lane + ".toml"), encoding="utf-8") as handle:
                    text = handle.read()
                self.assertEqual(matrix.aws_profile_names(text), {want})
                self.assertNotIn("env://", text, "a Bedrock lane must not also reference a forwarded key")

    def test_the_mantle_lane_carries_one_profile_credential_line_per_vocabulary(self) -> None:
        with open(os.path.join(self.paths.config_dir, "bedrock-mantle.toml"), encoding="utf-8") as handle:
            hits = matrix.AWS_PROFILE_CREDENTIAL_RE.findall(handle.read())
        self.assertEqual(len(hits), 3)

    def test_each_managed_login_declares_its_own_provider(self) -> None:
        rows = [
            ("antigravity", 'credential = "oauth://antigravity"\n', {"gemini"}),
            ("antigravity with a label", 'credential = "oauth://antigravity#work"\n', {"gemini"}),
            ("anthropic", 'credential = "oauth://anthropic"\n', {"anthropic"}),
            ("another vendor", 'credential = "oauth://codex"\n', set()),
            ("a vendor sharing the prefix", 'credential = "oauth://antigravity-x"\n', set()),
            ("a vendor sharing the anthropic prefix", 'credential = "oauth://anthropic-x"\n', set()),
        ]
        for name, text, want in rows:
            with self.subTest(name):
                self.assertEqual(matrix._config_providers(text), want)

    def test_a_profile_credential_declares_the_bedrock_provider(self) -> None:
        self.assertEqual(matrix._config_providers('credential = "aws://profile/x"\n'), {"bedrock"})
        self.assertEqual(matrix._config_providers('credential = "aws://chain"\n'), set())
        self.assertEqual(matrix._config_providers('credential = "aws://profile/a/b"\n'), set())

    def test_bedrock_lanes_are_the_aws_profile_lanes_while_every_lane_has_models(self) -> None:
        model_lanes = {m["lane"] for m in data_rows(self.paths.models_tsv)}

        lanes = matrix.bedrock_lanes(self.paths)

        self.assertEqual(model_lanes, BEDROCK_LANES | NON_BEDROCK_LANES)
        self.assertEqual(lanes, BEDROCK_LANES)

    def test_a_models_row_does_not_make_a_lane_bedrock(self) -> None:
        with open(self.paths.models_tsv, "a", encoding="utf-8") as handle:
            handle.write("openai-compat.ollama\tollama-planted\tplanted:1b\tlisted\tplanted\tno\n")

        lanes = matrix.bedrock_lanes(self.paths)

        self.assertNotIn("openai-compat.ollama", lanes)
        self.assertEqual(lanes, BEDROCK_LANES)

    def test_every_bedrock_row_uses_no_key_file(self) -> None:
        rows = [r for r in matrix.load_rows(self.paths) if "bedrock" in r.providers]
        self.assertEqual(len(rows), 27)
        self.assertEqual({r.key_file for r in rows}, {None})


class RefusalTests(MatrixTestCase):
    def assertRefusedNamingRow(self, needle: str) -> None:
        failures = self.refusals()
        where = f"{self.paths.cells_tsv}:{self.edited_line}:"
        self.assertTrue(
            any(f.startswith(where) and needle in f for f in failures),
            f"no failure names {where} with {needle!r}: {failures}",
        )

    def test_unknown_ingress(self) -> None:
        self.edit_cells(1, expected_ingress="gemini")
        self.assertRefusedNamingRow("unknown expected_ingress 'gemini'")

    def test_missing_lane_config(self) -> None:
        self.edit_cells(1, lane="no-such-lane")
        self.assertRefusedNamingRow("no lane config for lane 'no-such-lane'")

    def test_front_proxy_without_mitm(self) -> None:
        self.edit_cells(1, lane="anthropic-api", connection_mode="front-proxy", providers="anthropic", key_file="-", sweep="-")
        self.assertRefusedNamingRow("front-proxy needs a [mitm] block")

    def test_base_url_on_a_mitm_lane(self) -> None:
        self.edit_cells(1, lane="anthropic-api.front-proxy", connection_mode="base-url", providers="anthropic", key_file="-", sweep="-")
        self.assertRefusedNamingRow("carries a [mitm] block")

    def test_providers_that_disagree_with_the_lane_config(self) -> None:
        self.edit_cells(1, lane="anthropic-api", providers="bedrock", key_file="-", sweep="-")
        self.assertRefusedNamingRow("must name exactly ['anthropic']")

    def test_unknown_connection_mode(self) -> None:
        self.edit_cells(1, connection_mode="direct")
        self.assertRefusedNamingRow("unknown connection_mode 'direct'")

    def test_a_key_file_on_an_aws_profile_lane(self) -> None:
        self.edit_cells(1, lane="bedrock-invoke", providers="bedrock", key_file="bedrock-key", sweep="-")
        self.assertRefusedNamingRow("authenticates by AWS profile; its key_file must be '-'")

    def test_a_key_file_on_the_gemini_lane(self) -> None:
        self.edit_cells(self.data_row("codex.sh", GEMINI_LANE), key_file="gemini-api-key")
        self.assertRefusedNamingRow("provider 'gemini' authenticates by OAuth login; its key_file must be '-'")

    def test_key_file_with_a_path(self) -> None:
        self.edit_cells(1, lane="openai-compat.ollama", providers="ollama", key_file="../ollama-api-key", sweep="-")
        self.assertRefusedNamingRow("plain file name")

    def test_sweep_of_a_table_without_extras(self) -> None:
        self.edit_cells(self.data_row("claude-code.sh", "anthropic-api"), sweep="anthropic")
        self.assertRefusedNamingRow("sweep names 'anthropic', which has no extra-tier model in models.tsv")

    def test_a_cells_lane_without_models_rows(self) -> None:
        self.edit_cells(1, lane="openai-compat", providers="openai", key_file="openai-api-key", sweep="-")
        failures = self.refusals()
        self.assertIn("models.tsv: no rows for lane openai-compat", failures)
        self.assertIn("lane openai-compat: want exactly one primary, got []", failures)

    def test_a_models_lane_without_a_model_sources_row(self) -> None:
        with open(self.paths.model_sources_tsv, encoding="utf-8") as handle:
            kept = [line for line in handle if not line.startswith("bedrock-mantle\t")]
        with open(self.paths.model_sources_tsv, "w", encoding="utf-8") as handle:
            handle.writelines(kept)

        self.assertIn(
            f"{self.paths.model_sources_tsv}: no row for models.tsv lane bedrock-mantle", self.refusals()
        )

    def test_the_cli_refuses_a_bad_model_sources_row(self) -> None:
        with open(self.paths.model_sources_tsv, encoding="utf-8") as handle:
            text = handle.read()
        with open(self.paths.model_sources_tsv, "w", encoding="utf-8") as handle:
            handle.write(text.replace("gemini-cloud-code\thand\t", "gemini-cloud-code\tstale\t", 1))

        proc = subprocess.run(
            [sys.executable, "-I", MATRIX, "validate", "--root", self.root], capture_output=True, text=True
        )

        self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
        self.assertIn("state 'stale' not in ['hand', 'refreshed']", proc.stdout)

    def test_a_second_sweeper_for_one_provider_table(self) -> None:
        rows = data_rows(self.paths.cells_tsv)
        index = next(
            i for i, r in enumerate(rows)
            if r["lane"] == "bedrock-invoke" and r["sweep"] == "-"
        )
        self.edit_cells(index + 1, sweep="bedrock")
        self.assertTrue(any("must be swept by exactly one row" in f for f in self.refusals()))

    def test_an_unswept_provider_table(self) -> None:
        rows = data_rows(self.paths.cells_tsv)
        index = next(i for i, r in enumerate(rows) if r["sweep"] == "mantle-chat")
        self.edit_cells(index + 1, sweep="-")
        self.assertTrue(any("'mantle-chat' must be swept by exactly one row" in f for f in self.refusals()))


class ModelsTierTests(MatrixTestCase):
    def set_tier(self, nickname: str, tier: str) -> None:
        with open(self.paths.models_tsv, encoding="utf-8") as handle:
            lines = handle.read().split("\n")
        hits = [i for i, line in enumerate(lines) if line.split("\t")[1:2] == [nickname]]
        self.assertEqual(len(hits), 1, nickname)
        fields = lines[hits[0]].split("\t")
        fields[3] = tier
        lines[hits[0]] = "\t".join(fields)
        with open(self.paths.models_tsv, "w", encoding="utf-8") as handle:
            handle.write("\n".join(lines))

    def test_a_models_row_outside_the_known_tiers_is_refused(self) -> None:
        for tier in ("sweep", "lane-default", "gold"):
            with self.subTest(tier):
                self.set_tier("invoke-claude-haiku-5-5", tier)

                failures = self.refusals()

                self.assertTrue(
                    any(f"tier {tier!r} not in ['extra', 'listed', 'primary']" in f for f in failures), failures
                )

    def test_the_committed_models_carry_primary_extra_and_listed(self) -> None:
        tiers = {m["tier"] for m in data_rows(self.paths.models_tsv)}

        self.assertEqual(tiers, {"primary", "extra", "listed"})

    def test_listed_rows_are_not_candidates(self) -> None:
        listed = {(m["lane"], m["nickname"]) for m in data_rows(self.paths.models_tsv) if m["tier"] == "listed"}

        by_lane = matrix._candidates_by_lane(self.paths)

        self.assertTrue(listed)
        got = {(lane, c.nickname) for lane, cands in by_lane.items() for c in cands}
        self.assertEqual(got & listed, set())
        self.assertEqual(len(got), sum(1 for m in data_rows(self.paths.models_tsv) if m["tier"] != "listed"))

    def test_no_expanded_cell_uses_a_listed_nickname(self) -> None:
        models = data_rows(self.paths.models_tsv)
        listed = {(m["lane"], m["nickname"]) for m in models if m["tier"] == "listed"}
        extra = {(m["lane"], m["nickname"]) for m in models if m["tier"] == "extra"}

        used = {(s.lane, s.model) for s in matrix.expand(self.paths, matrix.load_rows(self.paths))}

        self.assertTrue(listed)
        self.assertEqual(used & listed, set())
        self.assertEqual(used & extra, extra)

    def drop_table(self, lane: str, nickname: str) -> None:
        config = os.path.join(self.paths.config_dir, lane + ".toml")
        with open(config, encoding="utf-8") as handle:
            text = handle.read()
        block = re.compile(r"^\[models\." + re.escape(nickname) + r"\]\n(?:[^\[\n].*\n)*\n", re.MULTILINE)
        text, count = block.subn("", text)
        self.assertEqual(count, 1, nickname)
        with open(config, "w", encoding="utf-8") as handle:
            handle.write(text)

    def test_an_extra_turned_listed_leaves_the_expansion(self) -> None:
        self.set_tier("invoke-claude-haiku-5-5", "listed")
        self.drop_table("bedrock-invoke", "invoke-claude-haiku-5-5")

        used = {(s.lane, s.model) for s in matrix.expand(self.paths, matrix.load_rows(self.paths))}

        self.assertNotIn(("bedrock-invoke", "invoke-claude-haiku-5-5"), used)
        self.assertIn(("bedrock-invoke", "invoke-claude-opus-5-5"), used)

    def test_each_committed_bedrock_lane_runs_one_primary_and_at_most_six_extras(self) -> None:
        models = data_rows(self.paths.models_tsv)
        lanes = sorted({m["lane"] for m in models})
        for lane in lanes:
            with self.subTest(lane):
                tiers = [m["tier"] for m in models if m["lane"] == lane]
                self.assertEqual(tiers.count("primary"), 1)
                self.assertLessEqual(tiers.count("extra"), 6)
        counts = [sum(1 for m in models if m["lane"] == lane) for lane in
                  ("bedrock-invoke", "bedrock-converse", "bedrock-mantle")]
        self.assertEqual(counts, [26, 106, 63])


PLANTED_OPENROUTER_LANE = "openai-compat.openrouter-planted"
OPENROUTER_CONFIG = """version = 5

[providers.openrouter]
format     = "openai-chat"
base_url   = "https://openrouter.ai/api/v1"
credential = "env://ROUTECTL_DRIVER_OPENROUTER_API_KEY"
auth       = "bearer"

[models.openrouter-primary]
provider = "openrouter"
upstream = "{upstream}"

[aliases]
default = "openrouter-primary"
"""


class LaneConfigWeldRuleTests(MatrixTestCase):
    """load_rows and `matrix.py validate` apply the switch-alias and
    free-only rules of the lane config weld."""

    def append(self, path: str, line: str) -> None:
        with open(path, "a", encoding="utf-8") as handle:
            handle.write(line + "\n")

    def add_switch_aliases(self, source: str, target: str) -> None:
        config = os.path.join(self.paths.config_dir, "bedrock-mantle.toml")
        with open(config, encoding="utf-8") as handle:
            kept = [line for line in handle if not line.startswith(('"switch-from" =', '"switch-target" ='))]
        with open(config, "w", encoding="utf-8") as handle:
            handle.writelines(kept)
        self.append(config, f'"switch-from" = "{source}"\n"switch-target" = "{target}"')

    def plant_openrouter_lane(self, upstream: str) -> None:
        ollama = next(r for r in data_rows(self.paths.cells_tsv) if r["lane"] == "openai-compat.ollama")
        row = dict(ollama, lane=PLANTED_OPENROUTER_LANE, providers="openrouter", key_file="openrouter-api-key", sweep="-")
        self.append(self.paths.cells_tsv, "\t".join(row[c] for c in matrix.CELLS_COLUMNS))
        self.append(self.paths.models_tsv, f"{PLANTED_OPENROUTER_LANE}\topenrouter-primary\t{upstream}\tprimary\tgpt-oss\tno")
        self.append(
            self.paths.model_sources_tsv, f"{PLANTED_OPENROUTER_LANE}\thand\t2026-12-01\topenrouter.ai models page\thand-unverified"
        )
        with open(os.path.join(self.paths.config_dir, PLANTED_OPENROUTER_LANE + ".toml"), "w", encoding="utf-8") as handle:
            handle.write(OPENROUTER_CONFIG.format(upstream=upstream))

    def paid_tsv(self) -> str:
        return os.path.join(os.path.dirname(self.paths.cells_tsv), PAID_LANES_TSV)

    def set_paid(self, lane: str) -> None:
        with open(self.paid_tsv(), encoding="utf-8") as handle:
            header = next(
                line.rstrip("\n").split("\t") for line in handle if line.strip() and not line.startswith("#")
            )
        row = ["-"] * len(header)
        row[header.index("lane")] = lane
        self.append(self.paid_tsv(), "\t".join(row))

    def free_only_refusals(self) -> list:
        return [f for f in self.refusals() if "must run a ':free' upstream" in f]

    def test_switch_aliases_across_formats_validate(self) -> None:
        self.add_switch_aliases("mantle-claude-opus-5-5", "mantle-gemma-4-26b-a4b")

        matrix.load_rows(self.paths)

    def test_switch_aliases_sharing_a_format_are_refused(self) -> None:
        self.add_switch_aliases("mantle-gpt-6-sol", "mantle-gpt-6-2-astra")

        self.assertTrue(
            any("lane bedrock-mantle: aliases 'switch-from' and 'switch-target' share format" in f
                for f in self.refusals())
        )

    def test_a_free_openrouter_lane_with_free_ids_validates(self) -> None:
        self.plant_openrouter_lane("openai/gpt-oss-120b:free")

        rows = matrix.load_rows(self.paths)

        self.assertIn(PLANTED_OPENROUTER_LANE, {r.lane for r in rows})

    def test_a_non_free_id_is_refused_until_the_lane_is_paid(self) -> None:
        self.plant_openrouter_lane("openai/gpt-oss-120b")
        with open(self.paid_tsv(), encoding="utf-8") as handle:
            committed_paid = handle.read()

        self.assertEqual(len(self.free_only_refusals()), 1)
        self.set_paid(PLANTED_OPENROUTER_LANE)
        matrix.load_rows(self.paths)
        with open(self.paid_tsv(), "w", encoding="utf-8") as handle:
            handle.write(committed_paid)
        self.assertEqual(len(self.free_only_refusals()), 1)

    def test_the_cli_refuses_a_non_free_id_on_a_free_lane(self) -> None:
        self.plant_openrouter_lane("openai/gpt-oss-120b")

        proc = subprocess.run(
            [sys.executable, "-I", MATRIX, "validate", "--root", self.root], capture_output=True, text=True
        )

        self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
        self.assertIn(f"lane {PLANTED_OPENROUTER_LANE} is not a paid lane", proc.stdout)


def case_ids(paths: matrix.Paths) -> list:
    return sorted(n[: -len(".json")] for n in os.listdir(paths.cases_dir) if n.endswith(".json"))


def is_bedrock_row(row: dict) -> bool:
    return "bedrock" in row["providers"].split(",")


def switch_case_ids(paths: matrix.Paths) -> set:
    found = set()
    for name in os.listdir(paths.cases_dir):
        if name.endswith(".json"):
            with open(os.path.join(paths.cases_dir, name), encoding="utf-8") as handle:
                if json.load(handle)["knobs"]["switch_model"] is True:
                    found.add(name[: -len(".json")])
    return found


def has_switch_aliases(paths: matrix.Paths, lane: str) -> bool:
    with open(os.path.join(paths.config_dir, lane + ".toml"), encoding="utf-8") as handle:
        text = handle.read()
    aliases = text.split("\n[aliases]\n", 1)[1].split("\n[", 1)[0] if "\n[aliases]\n" in text else ""
    return all(re.search(rf'^"{name}"\s*=', aliases, re.MULTILINE) for name in ("switch-from", "switch-target"))


def expected_counts(paths: matrix.Paths) -> dict:
    """The count formula, computed from the raw files without matrix.py:
    every cells.tsv row runs its lane's primary on every case except a
    switch_model case, which only rows whose driver is outside
    SWITCH_EXCLUDED on a lane with both switch aliases run, and its swept
    provider tables' extras on two cases, three with thinking."""
    cases = case_ids(paths)
    switch_cases = switch_case_ids(paths)
    models = data_rows(paths.models_tsv)
    providers = {}
    for lane in {m["lane"] for m in models}:
        with open(os.path.join(paths.config_dir, lane + ".toml"), encoding="utf-8") as handle:
            text = handle.read()
        for nick, provider in re.findall(r'^\[models\.([^\]]+)\]\nprovider += "([^"]+)"', text, re.MULTILINE):
            providers[(lane, nick)] = provider
    counts = {"bedrock": 0, "other": 0}
    for row in data_rows(paths.cells_tsv):
        lane_models = [m for m in models if m["lane"] == row["lane"] and m["tier"] != "listed"]
        swept = set() if row["sweep"] == "-" else set(row["sweep"].split(","))
        runs_switch = row["driver"] not in SWITCH_EXCLUDED and has_switch_aliases(paths, row["lane"])
        primary_cases = len(cases) if runs_switch else len(cases) - len(switch_cases)
        n = primary_cases * sum(1 for m in lane_models if m["tier"] == "primary")
        n += sum(
            2 + (1 if m["thinking"] == "yes" else 0)
            for m in lane_models
            if m["tier"] == "extra" and providers[(row["lane"], m["nickname"])] in swept
        )
        counts["bedrock" if is_bedrock_row(row) else "other"] += n
    return counts


def aliases_default(paths: matrix.Paths, lane: str) -> str:
    with open(os.path.join(paths.config_dir, lane + ".toml"), encoding="utf-8") as handle:
        found = re.findall(r'^default += "([^"]+)"$', handle.read(), re.MULTILINE)
    assert len(found) == 1, (lane, found)
    return found[0]


class ExpansionTests(MatrixTestCase):
    def expand(self) -> tuple:
        return matrix.expand(self.paths, matrix.load_rows(self.paths))

    def test_count_matches_the_formula(self) -> None:
        specs = self.expand()
        want = expected_counts(self.paths)

        got_bedrock = sum(1 for s in specs if s.lane in BEDROCK_LANES)
        got_other = sum(1 for s in specs if s.lane not in BEDROCK_LANES)

        self.assertEqual((got_bedrock, got_other), (want["bedrock"], want["other"]))
        self.assertGreater(want["bedrock"], 0)
        self.assertGreater(want["other"], 0)

    def test_non_bedrock_rows_run_their_lane_default_on_every_case(self) -> None:
        rows = [r for r in data_rows(self.paths.cells_tsv) if not is_bedrock_row(r)]

        specs = [s for s in self.expand() if s.lane not in BEDROCK_LANES and s.tier is ModelTier.PRIMARY]

        self.assertEqual({r["lane"] for r in rows}, NON_BEDROCK_LANES)
        self.assertEqual(
            sorted((s.driver, s.lane, s.connection_mode, s.model, s.case) for s in specs),
            sorted(
                (r["driver"], r["lane"], r["connection_mode"], aliases_default(self.paths, r["lane"]), case)
                for r in rows for case in committed_row_cases(self.paths, r)
            ),
        )

    def test_the_committed_expansion_has_the_hand_counted_cells_per_lane(self) -> None:
        got = Counter(s.lane for s in self.expand())

        self.assertEqual(dict(got), COMMITTED_LANE_CELLS)
        self.assertEqual(sum(got.values()), 820)

    def test_no_mantle_cell_runs_a_model_its_chat_route_refused(self) -> None:
        refused = {"mantle-gpt-oss-120b", "mantle-ministral-3-14b", "mantle-qwen3-235b-a22b"}
        tiers = {m["nickname"]: m["tier"] for m in data_rows(self.paths.models_tsv) if m["lane"] == "bedrock-mantle"}

        used = {s.model for s in self.expand() if s.lane == "bedrock-mantle"}

        self.assertIn("mantle-gemma-4-26b-a4b", used)
        self.assertEqual(used & refused, set())
        self.assertEqual({tiers[n] for n in refused}, {"listed"})

    def test_the_ergo_pin_is_held_on_its_regional_profile(self) -> None:
        # Held on purpose: Converse refused us.amazon.ergo-1.0 as an invalid
        # model identifier, and the saved profile and model listings do not
        # show why, so neither id moves until a listing or a capture does.
        ergo = {m["nickname"]: (m["upstream"], m["tier"])
                for m in data_rows(self.paths.models_tsv) if m["lane"] == "bedrock-converse" and m["family"] == "ergo"}

        used = {s.model for s in self.expand() if s.lane == "bedrock-converse" and s.tier is ModelTier.EXTRA}

        self.assertEqual(ergo, {
            "converse-ergo-1-0": ("us.amazon.ergo-1.0", "extra"),
            "converse-ergo-1-0-global": ("global.amazon.ergo-1.0", "listed"),
        })
        self.assertIn("converse-ergo-1-0", used)
        self.assertNotIn("converse-ergo-1-0-global", used)

    def test_every_deepseek_cell_precedes_every_other_cell(self) -> None:
        lanes = [s.lane for s in self.expand()]
        deepseek = [i for i, lane in enumerate(lanes) if lane in DEEPSEEK_LANES]

        self.assertEqual({lanes[i] for i in deepseek}, DEEPSEEK_LANES)
        self.assertEqual(deepseek, list(range(len(deepseek))))

    def test_every_nim_cell_follows_every_other_cell(self) -> None:
        lanes = [s.lane for s in self.expand()]
        nim = [i for i, lane in enumerate(lanes) if lane == NIM_LANE]

        self.assertGreater(len(nim), 0)
        self.assertEqual(nim, list(range(len(lanes) - len(nim), len(lanes))))

    def test_every_expanded_cell_is_primary_or_extra(self) -> None:
        tiers = {s.tier for s in self.expand()}

        self.assertEqual(tiers, {ModelTier.PRIMARY, ModelTier.EXTRA})

    def test_each_extra_candidate_runs_on_one_harness_row_only(self) -> None:
        models = data_rows(self.paths.models_tsv)
        sweep_nicks = {(m["lane"], m["nickname"]): m["thinking"] for m in models if m["tier"] == "extra"}
        rows_per_candidate = {}
        cases_per_candidate = {}
        for s in self.expand():
            if s.tier is ModelTier.EXTRA:
                rows_per_candidate.setdefault((s.lane, s.model), set()).add((s.driver, s.connection_mode))
                cases_per_candidate.setdefault((s.lane, s.model), []).append(s.case)

        self.assertEqual(set(rows_per_candidate), set(sweep_nicks))
        for key, drivers in rows_per_candidate.items():
            with self.subTest(key):
                self.assertEqual(len(drivers), 1)
                want = 3 if sweep_nicks[key] == "yes" else 2
                self.assertEqual(len(cases_per_candidate[key]), want)

    def test_the_sweep_set_is_baseline_tool_and_thinking_without_tools(self) -> None:
        cases = matrix.load_cases(self.paths.cases_dir)
        self.assertEqual(matrix.sweep_cases(cases, True), ("plain-turn-01", "tools-multiturn-01", "thinking-01"))
        self.assertEqual(matrix.sweep_cases(cases, False), ("plain-turn-01", "tools-multiturn-01"))

    def test_every_row_runs_the_primary_on_every_case(self) -> None:
        specs = self.expand()
        for row in data_rows(self.paths.cells_tsv):
            with self.subTest(row["driver"] + " " + row["lane"]):
                got = {s.case for s in specs
                       if s.driver == row["driver"] and s.lane == row["lane"] and s.tier is ModelTier.PRIMARY}
                self.assertEqual(got, set(committed_row_cases(self.paths, row)))

    def test_the_effort_case_runs_on_every_row_and_the_switch_case_only_where_committed(self) -> None:
        specs = self.expand()
        rows = data_rows(self.paths.cells_tsv)

        effort_rows = {(s.driver, s.lane) for s in specs if s.case == EFFORT_CASE}
        switch_rows = {(s.driver, s.lane) for s in specs if s.case == SWITCH_CASE}

        self.assertEqual(effort_rows, {(r["driver"], r["lane"]) for r in rows})
        self.assertEqual(switch_rows, COMMITTED_SWITCH_ROWS)
        self.assertEqual({s.tier for s in specs if s.case == SWITCH_CASE}, {ModelTier.PRIMARY})

    def test_cell_ids_are_safe_tokens(self) -> None:
        for s in self.expand():
            self.assertRegex(s.id, CELL_ID_RE)
            self.assertLessEqual(len(s.id), CELL_ID_MAX)

    def test_expansion_is_byte_identical_for_the_same_inputs(self) -> None:
        first = matrix.build_ledger(self.paths, self.key_dir).to_json()
        second = matrix.build_ledger(self.paths, self.key_dir).to_json()
        self.assertEqual(first, second)

    def test_the_cli_writes_byte_identical_run_json(self) -> None:
        argv = [sys.executable, "-I", MATRIX, "expand", "--root", self.root, "--key-dir", self.key_dir]
        outs = [subprocess.run(argv, capture_output=True, check=True).stdout for _ in range(2)]
        self.assertEqual(outs[0], outs[1])
        self.assertTrue(outs[0])

    def test_the_cli_prints_a_schema_3_ledger_with_no_identity(self) -> None:
        argv = [sys.executable, "-I", MATRIX, "expand", "--root", self.root, "--key-dir", self.key_dir]
        out = subprocess.run(argv, capture_output=True, check=True, text=True).stdout

        loaded = ledger.RunLedger.from_json(out)
        self.assertEqual(loaded.schema_version, 3)
        self.assertEqual(loaded.inputs.only, ())
        self.assertIsNone(loaded.identity)
        self.assertEqual(dict(loaded.token_budgets), {})
        self.assertIn('"image": null', out)
        self.assertIsNone(loaded.inputs.image)
        self.assertIn('"cell_timeout_s": null', out)
        self.assertIsNone(loaded.cell_timeout_s)

    def test_a_case_change_changes_the_run(self) -> None:
        before = matrix.build_ledger(self.paths, self.key_dir).to_json()
        os.remove(os.path.join(self.paths.cases_dir, "large-context-01.json"))
        self.assertNotEqual(matrix.build_ledger(self.paths, self.key_dir).to_json(), before)


SWITCH_CASE = "model-switch-01"
EFFORT_CASE = "effort-01"
SWITCH_LANE = "bedrock-mantle"
SWITCH_LANES = {SWITCH_LANE, "openai-compat.deepseek", "anthropic-api.deepseek"}
SWITCH_EXCLUDED = {"claude-code.sh", "hermes-anthropic.sh", "hermes-responses.sh", "hermes-chat.sh"}
# By hand from cells.tsv: the rows of the three switch lanes whose driver
# is outside SWITCH_EXCLUDED.
COMMITTED_SWITCH_ROWS = {
    (driver, lane)
    for lane in ("openai-compat.deepseek", "bedrock-mantle")
    for driver in ("claude-code-print.sh", "codex.sh", "pi-anthropic.sh", "pi-responses.sh", "pi-chat.sh")
} | {("claude-code-print.sh", "anthropic-api.deepseek"), ("codex.sh", "anthropic-api.deepseek")}
# By hand: rows x the 9 non-switch cases, plus the switch rows above, plus
# each swept extra on 3 cases (2 when models.tsv says thinking=no).
COMMITTED_LANE_CELLS = {
    "openai-compat.deepseek": 9 * 9 + 5 + 3,
    "anthropic-api.deepseek": 3 * 9 + 2 + 3,
    "openai-compat.opencode": 3 * 9 + 3 + 2,
    "anthropic-api": 9 * 9,
    "anthropic-api.front-proxy": 2 * 9,
    "openai-responses": 9 * 9,
    "bedrock-invoke": 9 * 9 + 6 * 3,
    "bedrock-converse": 9 * 9 + 5 * 3 + 1 * 2,
    "bedrock-mantle": 9 * 9 + 5 + 3 * 3,
    "openai-compat.ollama": 3 * 9,
    "openai-compat.openrouter": 3 * 9,
    "openai-compat.openrouter-paid": 3 * 9,
    "gemini-cloud-code": 9 * 9,
    "openai-compat.nim": 3 * 9 + 2 * 3,
}


DEPTH_DRIVERS = frozenset({
    "claude-code.sh",
    "claude-code-print.sh",
    "codex.sh",
    "hermes-anthropic.sh",
    "hermes-responses.sh",
    "hermes-chat.sh",
    "pi-anthropic.sh",
    "pi-responses.sh",
    "pi-chat.sh",
})
FRONT_PROXY_DRIVERS = frozenset({"claude-code.sh", "claude-code-print.sh"})
VENDOR_SET_DRIVERS = frozenset({"claude-code-print.sh", "codex.sh", "hermes-chat.sh"})
# The wanted denominator, written out by hand: every lane the release run
# owes a result for and the drivers it runs. Not derived from any table.
WANTED_LANE_DRIVERS = {
    "anthropic-api": DEPTH_DRIVERS,
    "openai-responses": DEPTH_DRIVERS,
    "bedrock-invoke": DEPTH_DRIVERS,
    "bedrock-converse": DEPTH_DRIVERS,
    "bedrock-mantle": DEPTH_DRIVERS,
    "openai-compat.deepseek": DEPTH_DRIVERS,
    "gemini-cloud-code": DEPTH_DRIVERS,
    "anthropic-api.front-proxy": FRONT_PROXY_DRIVERS,
    "openai-compat.ollama": VENDOR_SET_DRIVERS,
    "openai-compat.opencode": VENDOR_SET_DRIVERS,
    "openai-compat.nim": VENDOR_SET_DRIVERS,
    "openai-compat.openrouter": VENDOR_SET_DRIVERS,
    "openai-compat.openrouter-paid": VENDOR_SET_DRIVERS,
    "anthropic-api.deepseek": VENDOR_SET_DRIVERS,
}
WANTED_SWITCH_LANES = frozenset({"bedrock-mantle", "openai-compat.deepseek", "anthropic-api.deepseek"})


def lane_drivers(paths: matrix.Paths) -> dict:
    drivers: dict = {}
    for row in matrix.load_rows(paths):
        drivers.setdefault(row.lane, set()).add(row.driver)
    return {lane: frozenset(names) for lane, names in drivers.items()}


class DenominatorPinTests(MatrixTestCase):
    """The committed tables plan exactly the wanted lanes, each with its
    driver set, and switch cells only where wanted."""

    def test_the_committed_rows_are_exactly_the_wanted_lanes_and_drivers(self) -> None:
        self.assertEqual(len(DEPTH_DRIVERS), 9)

        got = lane_drivers(self.paths)

        self.assertEqual(got, WANTED_LANE_DRIVERS)

    def test_the_committed_expansion_has_switch_cells_only_on_the_wanted_lanes(self) -> None:
        specs = matrix.expand(self.paths, matrix.load_rows(self.paths))

        got = {s.lane for s in specs if s.case == SWITCH_CASE}

        self.assertEqual(got, WANTED_SWITCH_LANES)

    def lane_tables(self) -> dict:
        """{path: lane column index} of every table keyed by lane."""
        tables = (self.paths.models_tsv, self.paths.model_sources_tsv, self.paths.held_lanes_tsv,
                  os.path.join(os.path.dirname(self.paths.cells_tsv), PAID_LANES_TSV))
        return {self.paths.cells_tsv: 2, **{path: 0 for path in tables}}

    def drop_lane(self, committed: dict, lane: str) -> None:
        for path, column in self.lane_tables().items():
            kept = [line for line in committed[path].split("\n") if line.split("\t")[column:column + 1] != [lane]]
            with open(path, "w", encoding="utf-8") as handle:
                handle.write("\n".join(kept))

    def test_removing_any_one_lane_rows_breaks_the_pin(self) -> None:
        committed = {}
        for path in self.lane_tables():
            with open(path, encoding="utf-8") as handle:
                committed[path] = handle.read()
        for lane in sorted(WANTED_LANE_DRIVERS):
            with self.subTest(lane):
                self.drop_lane(committed, lane)

                got = lane_drivers(self.paths)

                self.assertEqual(set(got), set(WANTED_LANE_DRIVERS) - {lane})
                self.assertNotEqual(got, WANTED_LANE_DRIVERS)


def committed_row_cases(paths: matrix.Paths, row: dict) -> list:
    """The cases a committed row runs on its primary: every case but the
    switch case, which only the hand-listed switch rows run."""
    cases = [c for c in case_ids(paths) if c != SWITCH_CASE]
    return cases + [SWITCH_CASE] if (row["driver"], row["lane"]) in COMMITTED_SWITCH_ROWS else cases


class SwitchExpansionTests(MatrixTestCase):
    """A switch_model case runs only on the primary rows of a lane whose
    [aliases] define both switch aliases, never for an excluded driver and
    never in a sweep set. The committed bedrock-mantle and the two DeepSeek
    lane configs define both.
    The planted case is a tool-use-multiturn case whose id sorts before
    tools-multiturn-01, so a sweep set that took it would show it."""

    def setUp(self) -> None:
        super().setUp()
        with open(os.path.join(self.paths.cases_dir, "tools-multiturn-01.json"), encoding="utf-8") as handle:
            case = json.load(handle)
        case["case_id"] = SWITCH_CASE
        case["knobs"]["switch_model"] = True
        with open(os.path.join(self.paths.cases_dir, SWITCH_CASE + ".json"), "w", encoding="utf-8") as handle:
            json.dump(case, handle)

    def strip_switch_aliases(self, lane: str) -> None:
        config = os.path.join(self.paths.config_dir, lane + ".toml")
        with open(config, encoding="utf-8") as handle:
            lines = handle.readlines()
        kept = [line for line in lines if not line.startswith(('"switch-from" =', '"switch-target" ='))]
        self.assertEqual(len(lines) - len(kept), 2)
        with open(config, "w", encoding="utf-8") as handle:
            handle.writelines(kept)

    def switch_cells(self) -> list:
        specs = matrix.expand(self.paths, matrix.load_rows(self.paths))
        return [s for s in specs if s.case == SWITCH_CASE]

    def lane_drivers(self, lane: str) -> set:
        return {r["driver"] for r in data_rows(self.paths.cells_tsv) if r["lane"] == lane}

    def test_no_lane_expands_a_switch_cell_without_both_aliases(self) -> None:
        for lane in sorted(SWITCH_LANES):
            with self.subTest(lane):
                self.strip_switch_aliases(lane)

                self.assertNotIn(lane, {s.lane for s in self.switch_cells()})
        self.assertEqual(self.switch_cells(), [])

    def test_only_the_committed_switch_lanes_expand_switch_cells(self) -> None:
        cells = self.switch_cells()

        self.assertEqual({s.lane for s in cells}, SWITCH_LANES)
        lanes = {r["lane"] for r in data_rows(self.paths.cells_tsv)}
        self.assertEqual({lane for lane in lanes if has_switch_aliases(self.paths, lane)}, SWITCH_LANES)

    def test_a_switch_lane_runs_it_once_per_primary_row_but_the_excluded_drivers(self) -> None:
        all_cells = self.switch_cells()
        for lane in sorted(SWITCH_LANES):
            with self.subTest(lane):
                primary = aliases_default(self.paths, lane)

                cells = [s for s in all_cells if s.lane == lane]

                self.assertEqual(
                    sorted(s.driver for s in cells), sorted(self.lane_drivers(lane) - SWITCH_EXCLUDED)
                )
                self.assertTrue(cells)
                self.assertEqual({(s.tier, s.model) for s in cells}, {(ModelTier.PRIMARY, primary)})
                for s in cells:
                    self.assertEqual(s.id, f"{s.driver[: -len('.sh')]}.{lane}.base-url.{primary}.{SWITCH_CASE}")

    def test_the_drivers_that_cannot_switch_are_excluded_by_name(self) -> None:
        primary = aliases_default(self.paths, SWITCH_LANE)

        ids = {s.id for s in self.switch_cells()}

        self.assertEqual(matrix.SWITCH_EXCLUDED_DRIVERS, SWITCH_EXCLUDED)
        for driver in sorted(SWITCH_EXCLUDED):
            with self.subTest(driver):
                self.assertIn(driver, self.lane_drivers(SWITCH_LANE))
                self.assertNotIn(f"{driver[: -len('.sh')]}.{SWITCH_LANE}.base-url.{primary}.{SWITCH_CASE}", ids)
        self.assertIn(f"pi-chat.{SWITCH_LANE}.base-url.{primary}.{SWITCH_CASE}", ids)

    def test_sweep_sets_never_include_a_switch_case(self) -> None:
        cases = matrix.load_cases(self.paths.cases_dir)

        extras = [s for s in matrix.expand(self.paths, matrix.load_rows(self.paths)) if s.tier is ModelTier.EXTRA]

        self.assertTrue(extras)
        self.assertIn(SWITCH_LANE, {s.lane for s in extras})
        self.assertNotIn(SWITCH_CASE, {s.case for s in extras})
        self.assertEqual(matrix.sweep_cases(cases, True), ("plain-turn-01", "tools-multiturn-01", "thinking-01"))

    def test_count_matches_the_formula_with_a_switch_case(self) -> None:
        want = expected_counts(self.paths)

        specs = matrix.expand(self.paths, matrix.load_rows(self.paths))

        got = (
            sum(1 for s in specs if s.lane in BEDROCK_LANES),
            sum(1 for s in specs if s.lane not in BEDROCK_LANES),
        )
        self.assertEqual(got, (want["bedrock"], want["other"]))
        self.assertEqual(switch_case_ids(self.paths), {SWITCH_CASE})


class RunInputsTests(MatrixTestCase):
    """run_inputs records what the readers return for the committed files."""

    def test_the_recorded_inputs_equal_what_the_readers_return(self) -> None:
        sources = matrix.lane_configs.read_model_sources(
            self.paths.model_sources_tsv, {row["lane"] for row in data_rows(self.paths.models_tsv)}
        )

        inputs = matrix.run_inputs(self.paths)

        self.assertEqual(asdict(inputs.harness), matrix.harness_pins.read(self.root))
        self.assertEqual(asdict(inputs.compiled_clients), matrix.compiled_clients.read(self.root))
        self.assertEqual([asdict(m) for m in inputs.models], data_rows(self.paths.models_tsv))
        self.assertEqual([tuple(asdict(s).values()) for s in inputs.model_sources],
                         [tuple(s) for s in sources.values()])
        self.assertIsNone(inputs.image)

    def test_listed_rows_are_recorded(self) -> None:
        listed = [r for r in data_rows(self.paths.models_tsv) if r["tier"] == "listed"]
        self.assertTrue(listed, "the committed models.tsv must hold a listed row")

        recorded = [asdict(m) for m in matrix.run_inputs(self.paths).models if m.tier == "listed"]

        self.assertEqual(recorded, listed)

    def test_every_model_sources_row_is_recorded_in_file_order(self) -> None:
        lanes = [r["lane"] for r in data_rows(self.paths.model_sources_tsv)]

        recorded = [s.lane for s in matrix.run_inputs(self.paths).model_sources]

        self.assertEqual(recorded, lanes)

    def test_the_digests_cover_the_files_the_planned_cells_name(self) -> None:
        specs = matrix.expand(self.paths, matrix.load_rows(self.paths))
        picked = [s for s in specs if s.lane == "anthropic-api.front-proxy" and s.case == "plain-turn-01-fp"]
        self.assertTrue(picked, "the committed matrix must plan the variant lane")

        some, full = matrix.run_inputs(self.paths, picked), matrix.run_inputs(self.paths)

        self.assertEqual(dict(some.case_files), {
            "plain-turn-01-fp.json": matrix.file_sha256(os.path.join(self.paths.cases_dir, "plain-turn-01-fp.json"))})
        self.assertEqual(dict(some.lane_configs), {
            "anthropic-api.front-proxy.toml":
                matrix.file_sha256(os.path.join(self.paths.config_dir, "anthropic-api.front-proxy.toml"))})
        self.assertEqual(set(full.case_files), {s.case + ".json" for s in specs})
        self.assertEqual(set(full.lane_configs), {s.lane + ".toml" for s in specs})

    def test_an_edited_file_changes_its_own_digest_and_nothing_else(self) -> None:
        rows = [
            ("case file", "case_files", self.paths.cases_dir, "plain-turn-01.json"),
            ("lane config", "lane_configs", self.paths.config_dir, "anthropic-api.toml"),
            ("variant lane config", "lane_configs", self.paths.config_dir, "anthropic-api.front-proxy.toml"),
        ]
        for name, field, directory, file_name in rows:
            with self.subTest(name):
                before = matrix.build_ledger(self.paths, self.key_dir)
                with open(os.path.join(directory, file_name), "a", encoding="utf-8") as handle:
                    handle.write("\n")

                after = matrix.build_ledger(self.paths, self.key_dir)

                old, new = getattr(before.inputs, field), getattr(after.inputs, field)
                self.assertEqual([n for n in old if old[n] != new[n]], [file_name])
                self.assertEqual(replace(after, inputs=replace(after.inputs, **{field: old})), before)

    def test_an_unreadable_recorded_input_refuses_the_expansion(self) -> None:
        rows = [
            ("harness", os.path.join(self.root, "scripts", "container", "Dockerfile"), "ARG PINS_AS_OF=",
             matrix.harness_pins.HarnessPinsError, 2),
            ("model sources", self.paths.model_sources_tsv, "\thand\t", matrix.lane_configs.ModelSourcesError, 1),
        ]
        # The CLI exits 1 when load_rows refuses first, 2 when only run_inputs can.
        for name, path, needle, error, cli_rc in rows:
            with self.subTest(name):
                with open(path, encoding="utf-8") as handle:
                    text = handle.read()
                self.assertIn(needle, text)
                with open(path, "w", encoding="utf-8") as handle:
                    handle.write(text.replace(needle, needle + "x", 1))
                try:
                    with self.assertRaises(error):
                        matrix.run_inputs(self.paths)
                    argv = [sys.executable, "-I", MATRIX, "expand", "--root", self.root, "--key-dir", self.key_dir]
                    self.assertEqual(subprocess.run(argv, capture_output=True).returncode, cli_rc)
                finally:
                    with open(path, "w", encoding="utf-8") as handle:
                        handle.write(text)



class PreflightTests(MatrixTestCase):
    """Preflight over the lanes the committed held_lanes.tsv does not hold;
    a held lane never reaches preflight (HoldTests)."""

    def states_for(self, predicate) -> set:
        held = matrix.read_holds(self.paths)
        led = matrix.build_ledger(self.paths, self.key_dir)
        return {(e.state, e.reason, e.detail) for e in led.entries if e.spec.lane not in held and predicate(e.spec)}

    def key_cells(self, name: str):
        return lambda s: s.key_file == name

    def test_usable_keys_leave_cells_pending(self) -> None:
        self.assertEqual(self.states_for(lambda _: True), {(CellState.PENDING, None, None)})

    def test_missing_driver(self) -> None:
        os.remove(os.path.join(self.paths.drivers_dir, "pi-chat.sh"))
        self.assertEqual(self.states_for(lambda s: s.driver == "pi-chat.sh"), {(CellState.NOT_RUN, "driver", "missing")})
        self.assertEqual(self.states_for(lambda s: s.driver == "codex.sh"), {(CellState.PENDING, None, None)})

    def test_non_executable_driver(self) -> None:
        os.chmod(os.path.join(self.paths.drivers_dir, "codex.sh"), 0o644)
        self.assertEqual(self.states_for(lambda s: s.driver == "codex.sh"), {(CellState.NOT_RUN, "driver", "missing")})

    def test_credential_rows(self) -> None:
        name = "ollama-api-key"
        path = os.path.join(self.key_dir, name)
        rows = [
            ("missing", lambda: os.remove(path)),
            ("insecure-mode", lambda: os.chmod(path, 0o644)),
            ("insecure-mode", lambda: os.chmod(path, 0o640)),
            ("not-a-file", lambda: (os.remove(path), os.mkdir(path, 0o700))),
            ("empty", lambda: open(path, "w").close()),
            ("symlink", lambda: self.replace_with_symlink(path)),
            ("not-a-file", lambda: (os.remove(path), os.mkfifo(path, 0o600))),
        ]
        if os.geteuid() != 0:
            rows.append(("unreadable", lambda: os.chmod(path, 0o200)))
        for detail, plant in rows:
            with self.subTest(detail):
                if os.path.isdir(path) and not os.path.islink(path):
                    os.rmdir(path)
                elif os.path.lexists(path):
                    os.remove(path)
                write_keys(self.key_dir, {name})
                plant()

                self.assertEqual(self.states_for(self.key_cells(name)), {(CellState.NOT_RUN, "credential", detail)})
                self.assertEqual(self.states_for(lambda s: s.key_file is None), {(CellState.PENDING, None, None)})

    def replace_with_symlink(self, path: str) -> None:
        target = os.path.join(self._tmp.name, "real-key")
        write_keys(self._tmp.name, {"real-key"})
        os.remove(path)
        os.symlink(target, path)

    def test_a_key_owned_by_another_user(self) -> None:
        name = "ollama-api-key"
        other = os.geteuid() + 1
        with mock.patch.object(matrix.os, "geteuid", return_value=other):
            states = self.states_for(self.key_cells(name))
        self.assertEqual(states, {(CellState.NOT_RUN, "credential", "wrong-owner")})

    def test_preflight_judges_the_opened_descriptor_not_the_path(self) -> None:
        real_stat, real_lstat = os.stat, os.lstat
        by_path = []

        def guard(real):
            def spy(path, *args, **kwargs):
                if str(path).startswith(self.key_dir):
                    by_path.append(path)
                return real(path, *args, **kwargs)
            return spy

        with mock.patch.object(matrix.os, "stat", guard(real_stat)), mock.patch.object(matrix.os, "lstat", guard(real_lstat)):
            states = self.states_for(lambda s: s.key_file is not None)
        self.assertEqual(states, {(CellState.PENDING, None, None)})
        self.assertEqual(by_path, [], "key file judged by path, not by its open descriptor")


HELD_HEADER = "lane\tdetail\tnote\n"
HELD_LANE = "openai-compat.ollama"
CellStates = Tuple[CellState, Optional[str], Optional[str]]


class HoldTests(MatrixTestCase):
    def write_holds(self, *rows: str) -> None:
        """Replace held_lanes.tsv with one comment line, the header and
        `rows`; data row n is on line n + 2."""
        with open(self.paths.held_lanes_tsv, "w", encoding="utf-8") as handle:
            handle.write("# planted\n" + HELD_HEADER + "".join(row + "\n" for row in rows))

    def states_by_lane(self, led: ledger.RunLedger) -> Dict[str, Set[CellStates]]:
        out: Dict[str, Set[CellStates]] = {}
        for e in led.entries:
            out.setdefault(e.spec.lane, set()).add((e.state, e.reason, e.detail))
        return out

    def test_the_committed_table_holds_the_gemini_lane_only(self) -> None:
        real = matrix.Paths.from_root(REPO)

        holds = matrix.read_holds(real)

        self.assertEqual(holds, {GEMINI_LANE: "account-on-hold"})

    def test_every_gemini_cell_is_held_with_an_empty_key_dir(self) -> None:
        empty = os.path.join(self._tmp.name, "empty-keys")
        os.mkdir(empty, 0o700)

        lanes = self.states_by_lane(matrix.build_ledger(self.paths, empty))

        self.assertEqual(lanes[GEMINI_LANE], {(CellState.NOT_RUN, "held", "account-on-hold")})
        self.assertIn((CellState.NOT_RUN, "credential", "missing"), lanes["openai-compat.ollama"])

    def test_a_held_lane_is_not_run_held_with_its_detail_and_no_other_lane_moves(self) -> None:
        self.write_holds(f"{HELD_LANE}\taccount-on-hold\tplanted for the test")
        expected = matrix.expand(self.paths, matrix.load_rows(self.paths))

        led = matrix.build_ledger(self.paths, self.key_dir)

        self.assertEqual([e.spec for e in led.entries], list(expected))
        lanes = self.states_by_lane(led)
        self.assertEqual(lanes.pop(HELD_LANE), {(CellState.NOT_RUN, "held", "account-on-hold")})
        self.assertEqual(set().union(*lanes.values()), {(CellState.PENDING, None, None)})

    def test_a_held_lane_reads_held_whatever_its_key_or_driver(self) -> None:
        key = os.path.join(self.key_dir, "ollama-api-key")
        driver = os.path.join(self.paths.drivers_dir, "hermes-chat.sh")
        driver_mode = stat.S_IMODE(os.stat(driver).st_mode)
        rows = [
            ("missing key", lambda: os.remove(key), lambda: write_keys(self.key_dir, {"ollama-api-key"}),
             (CellState.NOT_RUN, "credential", "missing")),
            ("missing driver", lambda: os.chmod(driver, 0o644), lambda: os.chmod(driver, driver_mode),
             (CellState.NOT_RUN, "driver", "missing")),
        ]
        for name, plant, restore, unheld_state in rows:
            with self.subTest(name):
                plant()
                try:
                    self.write_holds()
                    unheld = self.states_by_lane(matrix.build_ledger(self.paths, self.key_dir))[HELD_LANE]
                    self.write_holds(f"{HELD_LANE}\tsmoke-failed\tplanted for the test")

                    held = self.states_by_lane(matrix.build_ledger(self.paths, self.key_dir))[HELD_LANE]
                finally:
                    restore()

                self.assertIn(unheld_state, unheld)
                self.assertEqual(held, {(CellState.NOT_RUN, "held", "smoke-failed")})

    def test_a_bad_row_is_refused_naming_its_line(self) -> None:
        rows = [
            ("lane not in cells.tsv", "no-such-lane\tsmoke-failed\tx", "is not a cells.tsv lane"),
            ("uppercase detail", f"{HELD_LANE}\tOn-Hold\tx", "is not a token"),
            ("detail with a space", f"{HELD_LANE}\ton hold\tx", "is not a token"),
            ("detail with a trailing dash", f"{HELD_LANE}\ton-hold-\tx", "is not a token"),
            ("detail over the cap", f"{HELD_LANE}\t{'a' * (ledger.DETAIL_MAX + 1)}\tx", "is not a token"),
            ("empty detail", f"{HELD_LANE}\t\tx", "is not a token"),
            ("empty note", f"{HELD_LANE}\tsmoke-failed\t ", "note is empty"),
        ]
        for name, row, needle in rows:
            with self.subTest(name):
                self.write_holds("anthropic-api\tsmoke-failed\ta good row first", row)

                with self.assertRaises(matrix.MatrixError) as caught:
                    matrix.read_holds(self.paths)

                self.assertEqual(len(caught.exception.failures), 1, caught.exception.failures)
                failure = caught.exception.failures[0]
                self.assertTrue(failure.startswith(f"{self.paths.held_lanes_tsv}:4: "), failure)
                self.assertIn(needle, failure)

    def test_a_lane_held_twice_is_refused_naming_the_second_line(self) -> None:
        self.write_holds(f"{HELD_LANE}\tsmoke-failed\tx", f"{HELD_LANE}\taccount-on-hold\ty")

        with self.assertRaises(matrix.MatrixError) as caught:
            matrix.read_holds(self.paths)

        self.assertEqual(caught.exception.failures, (f"{self.paths.held_lanes_tsv}:4: duplicates line 3 (same lane)",))

    def test_a_refused_table_refuses_the_expansion(self) -> None:
        self.write_holds("no-such-lane\tsmoke-failed\tx")

        with self.assertRaises(matrix.MatrixError):
            matrix.build_ledger(self.paths, self.key_dir)

    def test_a_flag_hold_adds_a_lane_and_never_changes_a_committed_one(self) -> None:
        committed = {HELD_LANE: "account-on-hold"}
        flags = {HELD_LANE: "smoke-failed", "anthropic-api": "smoke-failed"}

        holds = matrix.add_flag_holds(self.paths, committed, flags)

        self.assertEqual(holds, {HELD_LANE: "account-on-hold", "anthropic-api": "smoke-failed"})

    def test_a_flag_hold_on_a_lane_cells_tsv_does_not_name_is_refused(self) -> None:
        with self.assertRaises(matrix.MatrixError) as caught:
            matrix.add_flag_holds(self.paths, {}, {"no-such-lane": "smoke-failed", "anthropic-api": "smoke-failed"})

        self.assertEqual(
            caught.exception.failures, ("--hold names lane 'no-such-lane', which is not a cells.tsv lane",)
        )

    def test_holds_leave_an_already_marked_cell_as_it_is(self) -> None:
        led = ledger.RunLedger.new(
            matrix.run_inputs(self.paths), matrix.expand(self.paths, matrix.load_rows(self.paths))
        )
        first = next(e.spec for e in led.entries if e.spec.lane == HELD_LANE)
        led = led.transition(first.id, CellState.NOT_RUN, reason="driver", detail="missing")

        held = matrix.apply_holds(led, {HELD_LANE: "smoke-failed"})

        self.assertEqual((held.entry(first.id).reason, held.entry(first.id).detail), ("driver", "missing"))


class OpenKeyFileTests(MatrixTestCase):
    NAME = "ollama-api-key"

    def test_a_usable_key_yields_a_readable_descriptor(self) -> None:
        fd, problem = matrix.open_key_file(self.key_dir, self.NAME)
        self.assertIsNone(problem)
        assert fd is not None
        try:
            self.assertEqual(os.read(fd, 4096).decode().strip(), PLANTED_KEY)
        finally:
            os.close(fd)

    def test_a_problem_yields_no_descriptor(self) -> None:
        os.chmod(os.path.join(self.key_dir, self.NAME), 0o640)
        self.assertEqual(matrix.open_key_file(self.key_dir, self.NAME), (None, "insecure-mode"))

    def test_a_name_that_is_not_a_plain_file_name_is_refused(self) -> None:
        for name in ("../keys/" + self.NAME, "a/b", ".hidden", "", self.NAME + "\n"):
            with self.subTest(name):
                self.assertEqual(matrix.open_key_file(self.key_dir, name), (None, "bad-name"))

    def test_a_symlinked_key_dir_is_refused(self) -> None:
        link = os.path.join(self._tmp.name, "keys-link")
        os.symlink(self.key_dir, link)

        self.assertEqual(matrix.open_key_file(link, self.NAME), (None, "symlink"))

    def test_a_key_dir_that_is_a_file_is_not_reported_as_the_key(self) -> None:
        plain = os.path.join(self._tmp.name, "plain-file")
        open(plain, "w").close()
        self.assertEqual(matrix.open_key_file(plain, self.NAME), (None, "unreadable"))

    def test_a_symlinked_key_dir_is_refused_through_any_spelling(self) -> None:
        link = os.path.join(self._tmp.name, "keys-link")
        os.symlink(self.key_dir, link)
        for spelled, detail in ((link + "/", "symlink"), (link + "//", "symlink"), (link + "/.", "symlink")):
            with self.subTest(spelled):
                self.assertEqual(matrix.open_key_file(spelled, self.NAME), (None, detail))

    def test_dot_and_dotdot_key_dirs_resolve_from_the_working_directory(self) -> None:
        sub = os.path.join(self.key_dir, "sub")
        os.mkdir(sub, 0o700)
        cwd = os.getcwd()
        try:
            for start, spelled in ((self.key_dir, "."), (sub, ".."), (sub, "../")):
                with self.subTest(spelled):
                    os.chdir(start)
                    fd, problem = matrix.open_key_file(spelled, self.NAME)
                    self.assertIsNone(problem)
                    assert fd is not None
                    os.close(fd)
        finally:
            os.chdir(cwd)

    def test_an_empty_key_dir_is_refused(self) -> None:
        cwd = os.getcwd()
        try:
            os.chdir(self.key_dir)
            self.assertEqual(matrix.open_key_file("", self.NAME), (None, "bad-dir-path"))
        finally:
            os.chdir(cwd)

    def test_a_relative_key_dir_from_a_deleted_working_directory_is_unreadable(self) -> None:
        gone = os.path.join(self._tmp.name, "gone")
        os.mkdir(gone)
        cwd = os.getcwd()
        self.addCleanup(os.chdir, cwd)
        os.chdir(gone)
        os.rmdir(gone)

        self.assertEqual(matrix.open_key_file("keys", self.NAME), (None, "unreadable"))

    def test_the_root_directory_is_not_a_key_dir(self) -> None:
        self.assertEqual(matrix.open_key_file("/", self.NAME), (None, "bad-dir-path"))

    def test_dot_from_inside_a_symlinked_key_dir_is_its_real_directory(self) -> None:
        link = os.path.join(self._tmp.name, "keys-link")
        os.symlink(self.key_dir, link)
        cwd = os.getcwd()
        try:
            os.chdir(link)
            fd, problem = matrix.open_key_file(".", self.NAME)
        finally:
            os.chdir(cwd)
        self.assertIsNone(problem)
        assert fd is not None
        os.close(fd)

    def test_a_trailing_slash_on_a_real_key_dir_still_opens(self) -> None:
        fd, problem = matrix.open_key_file(self.key_dir + "/", self.NAME)
        self.assertIsNone(problem)
        assert fd is not None
        os.close(fd)

    @unittest.skipIf(os.geteuid() == 0, "root bypasses directory permissions")
    def test_a_key_dir_under_a_search_only_parent_is_usable(self) -> None:
        parent = os.path.dirname(self.key_dir)
        os.chmod(parent, 0o100)
        try:
            fd, problem = matrix.open_key_file(self.key_dir, self.NAME)
        finally:
            os.chmod(parent, 0o700)
        self.assertIsNone(problem)
        assert fd is not None
        os.close(fd)

    def test_a_missing_key_dir(self) -> None:
        self.assertEqual(matrix.open_key_file(os.path.join(self._tmp.name, "nope"), self.NAME), (None, "missing"))

    def test_a_group_or_other_writable_key_dir_is_refused(self) -> None:
        for mode in (0o770, 0o702):
            with self.subTest(oct(mode)):
                os.chmod(self.key_dir, mode)
                try:
                    result = matrix.open_key_file(self.key_dir, self.NAME)
                finally:
                    os.chmod(self.key_dir, 0o700)
                self.assertEqual(result, (None, "bad-dir-mode"))

    def test_a_readable_but_not_writable_key_dir_is_accepted(self) -> None:
        os.chmod(self.key_dir, 0o755)
        fd, problem = matrix.open_key_file(self.key_dir, self.NAME)
        self.assertIsNone(problem)
        assert fd is not None
        os.close(fd)

    def test_a_key_dir_owned_by_another_user_is_refused(self) -> None:
        real_fstat = os.fstat

        def dir_owned_by_someone_else(fd: int) -> os.stat_result:
            info = real_fstat(fd)
            fields = list(info)
            if stat.S_ISDIR(info.st_mode):
                fields[4] = os.geteuid() + 1
            return os.stat_result(fields)

        with mock.patch.object(matrix.os, "fstat", dir_owned_by_someone_else):
            result = matrix.open_key_file(self.key_dir, self.NAME)

        self.assertEqual(result, (None, "wrong-owner"))

    @unittest.skipUnless(os.geteuid() == 0, "chown to another uid needs root")
    def test_a_key_dir_really_owned_by_another_uid(self) -> None:
        os.chown(self.key_dir, 65534, -1)
        try:
            result = matrix.open_key_file(self.key_dir, self.NAME)
        finally:
            os.chown(self.key_dir, 0, -1)
        self.assertEqual(result, (None, "wrong-owner"))

    def test_the_key_is_opened_relative_to_the_checked_dir_descriptor(self) -> None:
        real_open = os.open
        calls = []

        def spy(path, flags, *args, **kwargs):
            calls.append((path, kwargs.get("dir_fd")))
            return real_open(path, flags, *args, **kwargs)

        real_open_dir = matrix.nofollow.open_dir
        dir_fds = []

        def open_dir(path):
            dir_fds.append(real_open_dir(path))
            return dir_fds[-1]

        with mock.patch.object(matrix.os, "open", spy), mock.patch.object(matrix.nofollow, "open_dir", open_dir):
            fd, _ = matrix.open_key_file(self.key_dir, self.NAME)
        assert fd is not None
        os.close(fd)

        key_opens = [c for c in calls if os.path.basename(str(c[0])) == self.NAME]
        self.assertEqual(key_opens, [(self.NAME, dir_fds[0])])

    def test_problem_paths_leave_no_descriptor_open(self) -> None:
        before = len(os.listdir("/proc/self/fd")) if os.path.isdir("/proc/self/fd") else None
        if before is None:
            self.skipTest("no /proc/self/fd")
        path = os.path.join(self.key_dir, self.NAME)
        for plant in (lambda: os.chmod(path, 0o644), lambda: open(path, "w").close()):
            plant()
            fd, problem = matrix.open_key_file(self.key_dir, self.NAME)
            self.assertIsNone(fd)
            self.assertIsNotNone(problem)
        os.chmod(self.key_dir, 0o770)
        try:
            self.assertEqual(matrix.open_key_file(self.key_dir, self.NAME), (None, "bad-dir-mode"))
        finally:
            os.chmod(self.key_dir, 0o700)
        os.remove(path)
        self.assertEqual(matrix.open_key_file(self.key_dir, self.NAME), (None, "missing"))
        self.assertEqual(len(os.listdir("/proc/self/fd")), before)

    def test_a_usable_key_leaves_only_the_returned_descriptor_open(self) -> None:
        if not os.path.isdir("/proc/self/fd"):
            self.skipTest("no /proc/self/fd")
        before = len(os.listdir("/proc/self/fd"))
        fd, _ = matrix.open_key_file(self.key_dir, self.NAME)
        assert fd is not None
        self.assertEqual(len(os.listdir("/proc/self/fd")), before + 1)
        os.close(fd)

    def test_not_run_cells_are_never_pass(self) -> None:
        os.chmod(os.path.join(self.key_dir, "ollama-api-key"), 0o644)
        os.remove(os.path.join(self.paths.drivers_dir, "codex.sh"))
        led = matrix.build_ledger(self.paths, self.key_dir)
        not_run = [e for e in led.entries if e.state is CellState.NOT_RUN]
        self.assertTrue(not_run)
        self.assertEqual({ledger.terminal_outcome(e) for e in not_run}, {Outcome.NOT_RUN})

    def test_no_key_value_in_run_json_or_messages(self) -> None:
        os.chmod(os.path.join(self.key_dir, "ollama-api-key"), 0o644)
        os.chmod(os.path.join(self.key_dir, sorted(self.key_names)[0]), 0o604)
        with open(os.path.join(self.key_dir, "ollama-api-key"), encoding="utf-8") as handle:
            self.assertIn(PLANTED_KEY, handle.read(), "the planted value is not in the key file")
        outputs = []
        for command in ("validate", "expand"):
            proc = subprocess.run(
                [sys.executable, "-I", MATRIX, command, "--root", self.root, "--key-dir", self.key_dir],
                capture_output=True, text=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            outputs.extend([proc.stdout, proc.stderr])
        run_json = outputs[2]
        self.assertIn('"credential"', run_json, "the planted insecure keys produced no credential row")
        for text in outputs:
            self.assertNotIn(PLANTED_KEY, text)
            self.assertNotIn(PLANTED_KEY[:16], text)

    def test_the_key_file_is_never_read(self) -> None:
        opened = []
        real_open = open

        def spy(path, *args, **kwargs):
            if str(path).startswith(self.key_dir):
                opened.append(path)
            return real_open(path, *args, **kwargs)

        def no_read(*_args: object) -> bytes:
            raise AssertionError("preflight read a descriptor")

        import builtins

        with mock.patch.object(builtins, "open", spy), mock.patch.object(matrix.os, "read", no_read):
            led = matrix.build_ledger(self.paths, self.key_dir)
        self.assertEqual(opened, [])
        self.assertTrue(any(e.spec.key_file for e in led.entries), "no cell has a key file to check")


if __name__ == "__main__":
    unittest.main()
