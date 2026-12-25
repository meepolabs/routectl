"""A schema 3 ledger.RunInputs for tests that need one but test nothing
about the committed inputs, and the copy of those committed files a
throwaway repo root needs for matrix.run_inputs to read it."""

from __future__ import annotations

import os
import shutil
import sys
from typing import Optional, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
WIRE_WATCH = os.path.dirname(HERE)
sys.path.insert(0, WIRE_WATCH)

import compiled_clients  # noqa: E402
import harness_pins  # noqa: E402
from ledger import CompiledClients, HarnessPins, ModelRow, ModelSourceRow, RunInputs  # noqa: E402

HARNESS = HarnessPins(
    claude="2.0.0", codex="0.100.0", pi="0.50.0", hermes="v2026.1.1",
    hermes_commit="0123456789abcdef0123456789abcdef01234567", as_of="2026-11-30",
)
COMPILED = CompiledClients(claude="2.0.0", codex="0.100.0")
MODELS = (
    ModelRow("openai-responses", "fixture-codex", "gpt-fixture", "primary", "gpt", "yes"),
    ModelRow("openai-responses", "fixture-listed", "gpt-listed", "listed", "gpt", "no"),
)
MODEL_SOURCES = (
    ModelSourceRow("openai-responses", "hand", "2026-10-15", "hand-picked in lane config", "hand-unverified"),
)
CASE_FILES = {"plain-turn-01.json": "d" * 64}
LANE_CONFIGS = {"openai-responses.toml": "e" * 64}


def run_inputs(
    cells_sha256: str = "a" * 64,
    models_sha256: str = "b" * 64,
    cases: Tuple[str, ...] = ("plain-turn-01",),
    image: Optional[str] = None,
) -> RunInputs:
    return RunInputs(
        cells_sha256=cells_sha256, models_sha256=models_sha256, cases=cases,
        harness=HARNESS, compiled_clients=COMPILED, models=MODELS,
        model_sources=MODEL_SOURCES, image=image,
        only=(), case_files=CASE_FILES, lane_configs=LANE_CONFIGS,
    )


def copy_recorded_sources(real_root: str, root: str) -> None:
    """Copy the Dockerfile, the pi lock and the two compiled-client source
    files from real_root to the same places under root."""
    rel_paths = [
        os.path.join(harness_pins.CONTAINER_DIR, harness_pins.DOCKERFILE),
        os.path.join(harness_pins.CONTAINER_DIR, harness_pins.PI_LOCK),
    ] + [rel_path for rel_path, _ in compiled_clients.CLIENTS.values()]
    for rel_path in rel_paths:
        target = os.path.join(root, rel_path)
        os.makedirs(os.path.dirname(target), exist_ok=True)
        shutil.copyfile(os.path.join(real_root, rel_path), target)
