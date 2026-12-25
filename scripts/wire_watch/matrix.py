#!/usr/bin/env python3
"""The wire-watch denominator: validate cells.tsv, expand it, preflight it.

Stdlib only (CI's Python predates tomllib). Reads the committed inputs
and produces a ledger.RunLedger whose cells are every (row, model, case)
the run owes, with the cells that cannot run already marked NOT_RUN.

cells.tsv (tab-separated, `#` comments, one header row) has one row per
(driver, lane, connection mode):
  driver            a file under scripts/drivers/ (e.g. codex.sh)
  expected_ingress  a member of scripts/drivers/lib/ingress_kinds.sh
  lane              scripts/drivers/config/<lane>.toml must exist
  connection_mode   base-url (config has no [mitm]) or front-proxy (has one)
  providers         comma list; exactly the providers whose
                    ROUTECTL_DRIVER_<PROVIDER>_* env refs the lane config
                    declares, plus `bedrock` when it declares an AWS
                    profile credential (`aws://profile/<name>`) and
                    `gemini` when it declares the `oauth://antigravity`
                    login and `anthropic` when it declares the
                    `oauth://anthropic` login (OAUTH_PROVIDERS; another
                    oauth:// vendor declares none)
  key_file          a file name in the key directory holding the one
                    provider's API key, or `-` when the credential is a seat,
                    an OAuth login or an AWS profile (always `-` for
                    `bedrock` and `gemini`)
  sweep             `-`, or the comma list of the lane config's provider
                    tables whose extra-tier models this row runs

Expansion. load_rows first runs the lane config weld
(lane_configs.check_weld, the one definition of the models.tsv contract):
each lane's models.tsv rows against its lane config (one primary, the
[aliases] default, no duplicate nickname or upstream, the extra cap and
family rule, upstreams equal to the config's, a [models.*] table for
exactly the run tiers, the `switch-from` and `switch-target` aliases both
or neither and on providers of different formats, and, on a lane outside
paid_lanes.tsv, only `:free` upstreams on an openrouter.ai provider), lane
coverage both ways with cells.tsv, and one well-formed model_sources.tsv
row per models.tsv lane; any weld failure refuses the rows. Every row runs
the lane's primary model on every case, and the ONE row naming a provider
table in `sweep` runs each extra-tier model of that table on the sweep set
-- the first baseline case, the first tool-use-multiturn case, and (only
where models.tsv says thinking=yes) the first thinking case without tools.
A listed-tier model is never expanded. Each provider table of a lane that
has extra-tier models must be swept by exactly one row, so the candidate
list is covered once and never multiplied by the harness count, and a
swept table must have at least one extra-tier model.

A case with knobs.switch_model true asks `switch-from` on its first turn
and `switch-target` after, so it runs only where both aliases exist: on
the primary rows of a lane whose [aliases] defines both, never in a sweep
set, and never for a driver in SWITCH_EXCLUDED_DRIVERS (a driver whose
client cannot change the model between turns). Its cell id names the
primary nickname like every primary cell.

A Bedrock lane is one whose cells.tsv rows name the `bedrock` provider
(the lane config signs with an AWS profile); models.tsv membership says
nothing about it.

Holds. held_lanes.tsv (tab-separated, `#` comments, header
`lane, detail, note`) is the committed list of lanes the run plans but does
not launch: `lane` a cells.tsv lane, at most one row each; `detail` the
NOT_RUN(held) detail token (ledger.DETAIL_RE, at most ledger.DETAIL_MAX
characters); `note` a nonempty line saying why. read_holds refuses the
table naming each bad line. A run may add holds (run.py --hold
LANE=TOKEN); add_flag_holds refuses a flag lane cells.tsv does not name,
and a committed row always keeps its own detail, so no flag can change or
lift it.

The steps that mark cells NOT_RUN before anything launches run in this
order, each over the cells the earlier ones left PENDING: apply_holds
marks every cell of a held lane NOT_RUN(held) with the hold's detail; then
preflight, per cell, marks a missing or non-executable driver file
NOT_RUN(driver), else a key file that fails `open_key_file`
NOT_RUN(credential) with that function's detail token. So a held cell
reads held whatever its driver or key file, and preflight never looks at
it. Preflight opens and fstat()s the key file and closes it unread, so no
key value can reach the ledger or a message.

Key files. `open_key_file(key_dir, name)` opens the key directory and then
the key relative to that directory's descriptor, and judges both open
descriptors, never a path, so what is checked is what is read. Neither the
key directory nor the key may be a symlink (O_NOFOLLOW on each): following
a link would let whoever can write it choose which file is exported. The
directory must be owned by the current user and writable by no one else,
so no other user can swap a key in after the check; the key must be a
regular, nonempty file owned by the current user with no group/other
permission bit. Path components above key_dir are trusted. key_dir is
first made absolute with os.path.abspath, which resolves `.` and `..`
lexically against the physical working directory, so `link/../keys` names
`<cwd>/keys`; whatever directory that names still has to pass the owner,
mode and no-symlink checks.

Preflight's verdict is only a forecast. The runner MUST call
open_key_file again at launch, unchanged, and read the key from the
descriptor it returns immediately before export, since the files can
change between preflight and launch.

Public API
  Paths.from_root(root)          the committed input locations
  CellRow                        one validated cells.tsv row
  MatrixError                    refusal; .failures names each bad row
  load_rows(paths)               validated rows (weld included), or
                                 MatrixError
  read_tsv(path, columns)        (line, row) pairs of a `#`-commented TSV
                                 with exactly that header, or MatrixError
  cell_lanes(cells_tsv)          the lane names cells.tsv rows name
  read_holds(paths)              {lane: detail} from held_lanes.tsv, or
                                 MatrixError naming each bad line
  add_flag_holds(paths, committed, flags)
                                 committed holds plus run-flag holds
                                 ({lane: detail}); MatrixError when a flag
                                 lane is not a cells.tsv lane; a committed
                                 lane keeps its committed detail
  bedrock_lanes(paths)           the lanes whose cells.tsv rows name the
                                 `bedrock` provider
  sorts_tools(config_path)       whether a lane config's egress renames and
                                 sorts a non-Claude-Code client's tools
                                 (the Anthropic login cloak); False for a
                                 config it cannot read
  tool_sort_lanes(paths)         the cells.tsv lanes sorts_tools holds for
  expand(paths, rows)            ordered ledger.CellSpec tuple
  SWITCH_EXCLUDED_DRIVERS        drivers never planned a switch_model case
  switch_lanes(paths, lanes)     the lanes among `lanes` whose [aliases]
                                 define both switch aliases
  open_key_file(key_dir, name)   (fd, None) for a usable key -- caller reads
                                 then closes fd -- or (None, detail token);
                                 checks key_dir and key by descriptor
  key_file_problem(key_dir, name)  None, or the NOT_RUN(credential) detail;
                                 open_key_file with the descriptor closed
  key_dir_problem(key_dir)       None, or the detail open_key_file would
                                 refuse key_dir itself with
  apply_holds(ledger, holds)     ledger with every PENDING cell of a held
                                 lane ({lane: detail}) NOT_RUN(held, detail)
  preflight(ledger, paths, key_dir)  ledger with unrunnable PENDING cells
                                 NOT_RUN; other cells are left as they are
  build_ledger(paths, key_dir)   load_rows + expand + apply_holds (the
                                 committed holds) + preflight
  file_sha256(path)              hex sha256 of a file's bytes, the digest
                                 run_inputs records
  run_inputs(paths, specs)       ledger.RunInputs: the cells.tsv and
                                 models.tsv digests, the case ids, the
                                 harness pins (harness_pins.read), the
                                 compiled client versions
                                 (compiled_clients.read), every models.tsv
                                 row and every model_sources.tsv row, the
                                 digest of each case file and lane config
                                 the cells `specs` name (every cell expand
                                 plans when not given), image None and no
                                 --only glob; raises one of INPUT_ERRORS
                                 when one of them cannot be read

CLI
  matrix.py validate [--root R]            exit 1 on any refused row
  matrix.py expand --key-dir D [--root R]  print run.json to stdout
"""

from __future__ import annotations

import errno
import hashlib
import os
import re
import stat
import sys
from dataclasses import dataclass
from typing import Dict, FrozenSet, Iterable, List, Mapping, Optional, Sequence, Set, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "..", "drivers", "config"))
sys.path.insert(0, os.path.join(HERE, "..", "drivers", "lib"))

import compiled_clients  # noqa: E402
import harness_pins  # noqa: E402
import lane_configs  # noqa: E402
import nofollow  # noqa: E402
import validate_case  # noqa: E402
from ledger import (  # noqa: E402
    CASE_SUFFIX,
    CONNECTION_MODES,
    DETAIL_MAX,
    DETAIL_RE,
    DRIVER_RE,
    KEY_FILE_RE,
    LANE_CONFIG_SUFFIX,
    LANE_RE,
    TOKEN_RE,
    CellSpec,
    CellState,
    CompiledClients,
    HarnessPins,
    ModelRow,
    ModelSourceRow,
    ModelTier,
    NotRunReason,
    RunInputs,
    RunLedger,
)

CELLS_COLUMNS = [
    "driver",
    "expected_ingress",
    "lane",
    "connection_mode",
    "providers",
    "key_file",
    "sweep",
]
NONE = "-"
HELD_COLUMNS = ["lane", "detail", "note"]

PROVIDER_REF_RE = re.compile(r"env://ROUTECTL_DRIVER_([A-Z0-9]+)_(?:API_KEY|ACCOUNT_ID|TOKEN)\b")
AWS_PROFILE_CREDENTIAL_RE = re.compile(r'^credential\s*=\s*"aws://profile/([^"/]+)"\s*$', re.MULTILINE)
# The provider whose credential is an AWS profile the runner is given, never
# a key file.
AWS_PROFILE_PROVIDER = "bedrock"
# Managed OAuth logins a lane config may name, by vendor, and the provider
# each declares. routectl accepts only such a login for some formats
# (gemini-cloud-code takes `oauth://antigravity` and refuses env://), so
# the lane has no key file. The Claude seat lanes name `oauth://anthropic`
# so they present the Claude Code identity; run_capture.sh forwards that
# provider's token and expiry from the seat, and the runner writes the
# cell's login file from them. Any other vendor declares no provider.
OAUTH_CREDENTIAL_RE = re.compile(r'^credential\s*=\s*"oauth://([a-z0-9-]+)(?:#[^"]*)?"\s*$', re.MULTILINE)
OAUTH_PROVIDERS = {"antigravity": "gemini", "anthropic": "anthropic"}
# Providers whose credential never comes from a key file, with how they
# authenticate.
KEYLESS_PROVIDERS = {AWS_PROFILE_PROVIDER: "AWS profile", "gemini": "OAuth login"}
MITM_RE = re.compile(r"^\[mitm\]$", re.MULTILINE)
INGRESS_BLOCK_RE = re.compile(
    r"^# --- BEGIN INGRESS_KINDS ---\n(.*?)^# --- END INGRESS_KINDS ---$",
    re.MULTILINE | re.DOTALL,
)
INGRESS_ITEM_RE = re.compile(r'^\s*"([a-z0-9-]+)"\s*$')

# The sweep set, by the case's wire_pattern: the first case id in sorted
# order that matches is the one swept.
SWEEP_BASELINE = "baseline"
SWEEP_TOOL = "tool-use-multiturn"
SWEEP_THINKING = "thinking"

# Drivers that cannot change the model between turns and so never run a
# switch_model case: claude-code.sh holds one interactive client across
# turns, and hermes refuses a resumed session whose model differs from the
# one it was created with.
SWITCH_EXCLUDED_DRIVERS = frozenset(
    {"claude-code.sh", "hermes-anthropic.sh", "hermes-responses.sh", "hermes-chat.sh"}
)

# Any group/other bit: the key must be readable by its owner alone.
INSECURE_MODE_BITS = 0o077


class MatrixError(Exception):
    def __init__(self, failures: Sequence[str]) -> None:
        super().__init__("\n".join(failures))
        self.failures = tuple(failures)


@dataclass(frozen=True)
class Paths:
    root: str
    cells_tsv: str
    models_tsv: str
    model_sources_tsv: str
    held_lanes_tsv: str
    config_dir: str
    cases_dir: str
    drivers_dir: str
    ingress_kinds_sh: str

    @staticmethod
    def from_root(root: str) -> "Paths":
        scripts = os.path.join(root, "scripts")
        return Paths(
            root=root,
            cells_tsv=os.path.join(scripts, "wire_watch", "cells.tsv"),
            models_tsv=os.path.join(scripts, "wire_watch", "models.tsv"),
            model_sources_tsv=os.path.join(scripts, "wire_watch", "model_sources.tsv"),
            held_lanes_tsv=os.path.join(scripts, "wire_watch", "held_lanes.tsv"),
            config_dir=os.path.join(scripts, "drivers", "config"),
            cases_dir=os.path.join(scripts, "drivers", "cases"),
            drivers_dir=os.path.join(scripts, "drivers"),
            ingress_kinds_sh=os.path.join(scripts, "drivers", "lib", "ingress_kinds.sh"),
        )


@dataclass(frozen=True)
class CellRow:
    line: int
    driver: str
    expected_ingress: str
    lane: str
    connection_mode: str
    providers: Tuple[str, ...]
    key_file: Optional[str]
    sweep: Tuple[str, ...]


@dataclass(frozen=True)
class Candidate:
    nickname: str
    provider: str
    tier: ModelTier
    thinking: bool


@dataclass(frozen=True)
class Case:
    case_id: str
    wire_pattern: str
    tools: bool
    switch_model: bool


def read_ingress_kinds(path: str) -> Tuple[str, ...]:
    with open(path, encoding="utf-8") as handle:
        block = INGRESS_BLOCK_RE.search(handle.read())
    if block is None:
        raise MatrixError([f"{path}: INGRESS_KINDS sentinels not found"])
    kinds = tuple(m.group(1) for m in map(INGRESS_ITEM_RE.match, block.group(1).splitlines()) if m)
    if not kinds:
        raise MatrixError([f"{path}: INGRESS_KINDS is empty"])
    return kinds


def read_tsv(path: str, columns: List[str]) -> List[Tuple[int, Dict[str, str]]]:
    rows: List[Tuple[int, Dict[str, str]]] = []
    header_seen = False
    with open(path, encoding="utf-8") as handle:
        for number, raw in enumerate(handle, start=1):
            line = raw.rstrip("\n")
            if line.startswith("#") or not line.strip():
                continue
            fields = line.split("\t")
            if not header_seen:
                if fields != columns:
                    raise MatrixError([f"{path}:{number}: header must be {columns}, got {fields}"])
                header_seen = True
                continue
            if len(fields) != len(columns):
                raise MatrixError([f"{path}:{number}: expected {len(columns)} columns, got {len(fields)}"])
            rows.append((number, dict(zip(columns, fields))))
    if not header_seen:
        raise MatrixError([f"{path}: no header row"])
    return rows


def cell_lanes(cells_tsv: str) -> FrozenSet[str]:
    """Every lane a cells.tsv row names; only the header and column count
    are checked, not the rows themselves."""
    return frozenset(raw["lane"] for _, raw in read_tsv(cells_tsv, CELLS_COLUMNS))


def _hold_detail_problem(detail: str) -> Optional[str]:
    if len(detail) > DETAIL_MAX or not DETAIL_RE.fullmatch(detail):
        return f"detail {detail!r} is not a token matching {DETAIL_RE.pattern} (at most {DETAIL_MAX} characters)"
    return None


def _hold_row_problems(raw: Dict[str, str], lanes: FrozenSet[str], seen: Dict[str, int]) -> List[str]:
    problems: List[str] = []
    if raw["lane"] not in lanes:
        problems.append(f"lane {raw['lane']!r} is not a cells.tsv lane")
    elif raw["lane"] in seen:
        problems.append(f"duplicates line {seen[raw['lane']]} (same lane)")
    detail = _hold_detail_problem(raw["detail"])
    if detail is not None:
        problems.append(detail)
    if not raw["note"].strip():
        problems.append("note is empty")
    return problems


def read_holds(paths: Paths) -> Dict[str, str]:
    """{lane: detail} for every held_lanes.tsv row. Raises MatrixError
    naming every bad line, or the header or column count that stopped the
    read."""
    lanes = cell_lanes(paths.cells_tsv)
    failures: List[str] = []
    seen: Dict[str, int] = {}
    holds: Dict[str, str] = {}
    for number, raw in read_tsv(paths.held_lanes_tsv, HELD_COLUMNS):
        problems = _hold_row_problems(raw, lanes, seen)
        seen.setdefault(raw["lane"], number)
        failures.extend(f"{paths.held_lanes_tsv}:{number}: {p}" for p in problems)
        if not problems:
            holds[raw["lane"]] = raw["detail"]
    if failures:
        raise MatrixError(failures)
    return holds


def add_flag_holds(paths: Paths, committed: Mapping[str, str], flags: Mapping[str, str]) -> Dict[str, str]:
    """The committed holds plus the run's flag holds. A flag naming a lane
    cells.tsv does not name is refused; one naming a committed lane is
    dropped, so the committed detail stands."""
    lanes = cell_lanes(paths.cells_tsv)
    unknown = sorted(lane for lane in flags if lane not in lanes)
    if unknown:
        raise MatrixError([f"--hold names lane {lane!r}, which is not a cells.tsv lane" for lane in unknown])
    return {**flags, **committed}


def _split_list(value: str) -> Tuple[str, ...]:
    return () if value == NONE else tuple(value.split(","))


def _config_providers(text: str) -> Set[str]:
    declared = {m.group(1).lower() for m in PROVIDER_REF_RE.finditer(text)}
    if AWS_PROFILE_CREDENTIAL_RE.search(text):
        declared.add(AWS_PROFILE_PROVIDER)
    declared.update(OAUTH_PROVIDERS[v] for v in OAUTH_CREDENTIAL_RE.findall(text) if v in OAUTH_PROVIDERS)
    return declared


def aws_profile_names(text: str) -> Set[str]:
    """The profile names a lane config's `aws://profile/<name>` credentials
    reference."""
    return {m.group(1) for m in AWS_PROFILE_CREDENTIAL_RE.finditer(text)}


def _provider_tables(tables: lane_configs.Tables) -> Set[str]:
    prefix = "providers."
    return {
        name[len(prefix):]
        for name in tables
        if name.startswith(prefix) and "." not in name[len(prefix):]
    }


def bedrock_lanes(paths: Paths) -> Set[str]:
    """Lanes whose egress is AWS Bedrock: a cells.tsv row on them names the
    AWS-profile provider. load_rows holds that column to the lane config's
    credentials, so this follows the config, never models.tsv."""
    return {
        raw["lane"]
        for _, raw in read_tsv(paths.cells_tsv, CELLS_COLUMNS)
        if AWS_PROFILE_PROVIDER in _split_list(raw["providers"])
    }


ANTHROPIC_LOGIN_RE = re.compile(r"^oauth://anthropic(?:#.*)?$")
ANTHROPIC_API_HOST = "api.anthropic.com"
ANTHROPIC_FORMAT = "anthropic-messages"


def _raw_flag(raw: str) -> str:
    return raw.split("#", 1)[0].strip()


def _cloaked_provider(table: Mapping[str, str]) -> bool:
    """A provider presenting the Claude Code identity: routectl's own
    Anthropic login on the first-party host, cloak not switched off."""
    value = lambda key: lane_configs.string_value(table.get(key, "")) or ""  # noqa: E731
    host = lane_configs.URL_HOST_RE.match(value("base_url"))
    return (ANTHROPIC_LOGIN_RE.fullmatch(value("credential")) is not None
            and value("format") == ANTHROPIC_FORMAT
            and host is not None and host.group(1) == ANTHROPIC_API_HOST
            and value("cloak_mode") != "never")


def sorts_tools(config_path: str) -> bool:
    try:
        tables = lane_configs.read_config(config_path)
    except (OSError, UnicodeDecodeError, lane_configs.ParseError):
        return False
    if _raw_flag(tables.get("cache", {}).get("normalize_tools", "true")) == "false":
        return False
    return any(_cloaked_provider(tables["providers." + name]) for name in _provider_tables(tables))


def tool_sort_lanes(paths: Paths) -> FrozenSet[str]:
    return frozenset(lane for lane in cell_lanes(paths.cells_tsv)
                     if sorts_tools(os.path.join(paths.config_dir, lane + ".toml")))


def _row_failures(paths: Paths, raw: Dict[str, str], kinds: Tuple[str, ...]) -> List[str]:
    failures: List[str] = []
    if not DRIVER_RE.fullmatch(raw["driver"]):
        failures.append(f"driver {raw['driver']!r} must match {DRIVER_RE.pattern}")
    if raw["expected_ingress"] not in kinds:
        failures.append(f"unknown expected_ingress {raw['expected_ingress']!r} (known: {', '.join(kinds)})")
    mode = raw["connection_mode"]
    if mode not in CONNECTION_MODES:
        failures.append(f"unknown connection_mode {mode!r} (known: {', '.join(CONNECTION_MODES)})")
    key_file = raw["key_file"]
    providers = _split_list(raw["providers"])
    if key_file != NONE and not KEY_FILE_RE.fullmatch(key_file):
        failures.append(f"key_file {key_file!r} must be '-' or a plain file name")
    if key_file != NONE and len(providers) != 1:
        failures.append("a key_file serves exactly one provider")
    if key_file != NONE:
        for provider in sorted(set(providers) & set(KEYLESS_PROVIDERS)):
            failures.append(f"provider {provider!r} authenticates by {KEYLESS_PROVIDERS[provider]}; its key_file must be '-'")
    if not LANE_RE.fullmatch(raw["lane"]):
        failures.append(f"lane {raw['lane']!r} must match {LANE_RE.pattern}")
        return failures
    config = os.path.join(paths.config_dir, raw["lane"] + ".toml")
    if not os.path.isfile(config):
        failures.append(f"no lane config for lane {raw['lane']!r} at {config}")
        return failures
    with open(config, encoding="utf-8") as handle:
        text = handle.read()
    has_mitm = MITM_RE.search(text) is not None
    if mode == "front-proxy" and not has_mitm:
        failures.append(f"connection_mode front-proxy needs a [mitm] block in {config}, which has none")
    if mode == "base-url" and has_mitm:
        failures.append(f"connection_mode base-url refuses {config}: it carries a [mitm] block")
    declared = _config_providers(text)
    if not providers or set(providers) != declared or len(set(providers)) != len(providers):
        failures.append(f"providers {raw['providers']!r} must name exactly {sorted(declared)}")
    sweep = _split_list(raw["sweep"])
    if sweep:
        tables = _provider_tables(lane_configs.read_config(config))
        for name in sweep:
            if name not in tables:
                failures.append(f"sweep names {name!r}, not a provider table of {config}")
    return failures


def _candidate_failures(paths: Paths, rows: List[CellRow]) -> List[str]:
    """Every swept provider table has an extra, and every table with
    extras is swept once. A lane's primary is the weld's to check."""
    failures: List[str] = []
    by_lane = _candidates_by_lane(paths)
    for row in rows:
        have = {c.provider for c in by_lane.get(row.lane, []) if c.tier is ModelTier.EXTRA}
        for name in row.sweep:
            if name not in have:
                failures.append(
                    f"{paths.cells_tsv}:{row.line}: sweep names {name!r}, which has no extra-tier model in models.tsv"
                )
    for lane in sorted(by_lane):
        need = sorted({c.provider for c in by_lane[lane] if c.tier is ModelTier.EXTRA})
        for provider in need:
            sweepers = [r.line for r in rows if r.lane == lane and provider in r.sweep]
            if len(sweepers) != 1:
                failures.append(
                    f"lane {lane}: provider {provider!r} must be swept by exactly one row, got lines {sweepers}"
                )
    return failures


def _weld_failures(paths: Paths) -> List[str]:
    """The lane config weld the lane config self-test runs, over these
    paths and the paid lanes of the paid_lanes.tsv beside cells.tsv (read
    here by its lane column: paid_lanes imports this module). A parse
    error propagates as lane_configs.ParseError, a missing table as
    OSError."""
    paid_tsv = os.path.join(os.path.dirname(paths.cells_tsv), "paid_lanes.tsv")
    return lane_configs.check_weld(
        paths.models_tsv,
        paths.cells_tsv,
        paths.config_dir,
        paths.model_sources_tsv,
        lane_configs.read_lane_column(paid_tsv),
    )


def load_rows(paths: Paths) -> Tuple[CellRow, ...]:
    """Validated cells.tsv rows, once the lane config weld holds. Raises
    MatrixError naming every bad row or weld failure."""
    kinds = read_ingress_kinds(paths.ingress_kinds_sh)
    failures: List[str] = []
    rows: List[CellRow] = []
    seen: Dict[Tuple[str, str, str], int] = {}
    for number, raw in read_tsv(paths.cells_tsv, CELLS_COLUMNS):
        where = f"{paths.cells_tsv}:{number}"
        problems = _row_failures(paths, raw, kinds)
        key = (raw["driver"], raw["lane"], raw["connection_mode"])
        if key in seen:
            problems.append(f"duplicates line {seen[key]} (same driver, lane, connection_mode)")
        seen.setdefault(key, number)
        failures.extend(f"{where}: {p}" for p in problems)
        if not problems:
            rows.append(
                CellRow(
                    line=number,
                    driver=raw["driver"],
                    expected_ingress=raw["expected_ingress"],
                    lane=raw["lane"],
                    connection_mode=raw["connection_mode"],
                    providers=_split_list(raw["providers"]),
                    key_file=None if raw["key_file"] == NONE else raw["key_file"],
                    sweep=_split_list(raw["sweep"]),
                )
            )
    if not rows and not failures:
        failures.append(f"{paths.cells_tsv}: no rows")
    if not failures:
        failures.extend(_weld_failures(paths))
    if not failures:
        failures.extend(_candidate_failures(paths, rows))
    if failures:
        raise MatrixError(failures)
    return tuple(rows)


def _candidates_by_lane(paths: Paths) -> Dict[str, List[Candidate]]:
    rows = lane_configs.read_models_tsv(paths.models_tsv)
    configs: Dict[str, lane_configs.Tables] = {}
    out: Dict[str, List[Candidate]] = {}
    for number, row in rows:
        lane = row["lane"]
        if row["tier"] == "listed":
            continue
        if lane not in configs:
            configs[lane] = lane_configs.model_tables(
                lane_configs.read_config(os.path.join(paths.config_dir, lane + ".toml"))
            )
        model = configs[lane].get(row["nickname"])
        provider = lane_configs.string_value(model.get("provider", "")) if model else None
        if provider is None:
            raise MatrixError([f"{paths.models_tsv}:{number}: {row['nickname']} has no provider in its lane config"])
        if row["tier"] not in lane_configs.RUN_TIERS:
            raise MatrixError([f"{paths.models_tsv}:{number}: tier {row['tier']!r} not in {sorted(lane_configs.TIERS)}"])
        out.setdefault(lane, []).append(
            Candidate(
                nickname=row["nickname"],
                provider=provider,
                tier=ModelTier(row["tier"]),
                thinking=row["thinking"] == "yes",
            )
        )
    return out


def load_cases(cases_dir: str) -> Tuple[Case, ...]:
    names = sorted(n for n in os.listdir(cases_dir) if n.endswith(".json"))
    cases: List[Case] = []
    for name in names:
        try:
            parsed = validate_case.validate(os.path.join(cases_dir, name))
        except validate_case.CaseError as exc:
            raise MatrixError([f"{os.path.join(cases_dir, name)}: {exc}"]) from exc
        knobs = parsed["knobs"]
        cases.append(Case(parsed["case_id"], parsed["wire_pattern"], knobs["tools"], knobs["switch_model"]))
    if not cases:
        raise MatrixError([f"{cases_dir}: no case files"])
    # By case id, not file name: `plain-turn-01-fp.json` sorts before
    # `plain-turn-01.json`, and the sweep set takes the first match.
    return tuple(sorted(cases, key=lambda c: c.case_id))


def sweep_cases(cases: Sequence[Case], thinking: bool) -> Tuple[str, ...]:
    """The sweep set for one candidate, in a fixed order."""

    def first(pattern: str, tools: Optional[bool] = None) -> str:
        for case in cases:
            if case.switch_model:
                continue
            if case.wire_pattern == pattern and (tools is None or case.tools == tools):
                return case.case_id
        raise MatrixError([f"no {pattern} case for the sweep set"])

    picked = [first(SWEEP_BASELINE), first(SWEEP_TOOL)]
    if thinking:
        picked.append(first(SWEEP_THINKING, tools=False))
    return tuple(picked)


def _models_for(row: CellRow, candidates: Sequence[Candidate]) -> List[Tuple[str, ModelTier, Optional[bool]]]:
    """(nickname, tier, thinking) for one row; thinking None = every case."""
    if not any(c.tier is ModelTier.PRIMARY for c in candidates):
        raise MatrixError([f"lane {row.lane}: models.tsv has no primary row for it"])
    picked: List[Tuple[str, ModelTier, Optional[bool]]] = [
        (c.nickname, c.tier, None) for c in candidates if c.tier is ModelTier.PRIMARY
    ]
    picked.extend(
        (c.nickname, c.tier, c.thinking)
        for c in candidates
        if c.tier is ModelTier.EXTRA and c.provider in row.sweep
    )
    return picked


def switch_lanes(paths: Paths, lanes: Iterable[str]) -> FrozenSet[str]:
    """The lanes whose [aliases] define both switch aliases."""
    found = set()
    for lane in set(lanes):
        tables = lane_configs.read_config(os.path.join(paths.config_dir, lane + ".toml"))
        aliases = tables.get("aliases", {})
        if all(name in aliases for name in lane_configs.SWITCH_ALIASES):
            found.add(lane)
    return frozenset(found)


def _primary_cases(row: CellRow, cases: Sequence[Case], switching: FrozenSet[str]) -> Tuple[str, ...]:
    """Every case for a primary model on this row, less switch_model cases
    unless the row's lane switches and its driver is not excluded."""
    runs_switch = row.lane in switching and row.driver not in SWITCH_EXCLUDED_DRIVERS
    return tuple(c.case_id for c in cases if runs_switch or not c.switch_model)


def cell_id(row: CellRow, model: str, case: str) -> str:
    return ".".join((row.driver[: -len(".sh")], row.lane, row.connection_mode, model, case))


def expand(paths: Paths, rows: Sequence[CellRow]) -> Tuple[CellSpec, ...]:
    cases = load_cases(paths.cases_dir)
    by_lane = _candidates_by_lane(paths)
    switching = switch_lanes(paths, (row.lane for row in rows))
    specs: List[CellSpec] = []
    for row in rows:
        for model, tier, thinking in _models_for(row, by_lane.get(row.lane, [])):
            if not TOKEN_RE.fullmatch(model):
                raise MatrixError([f"model nickname {model!r} is not a safe token"])
            chosen = _primary_cases(row, cases, switching) if thinking is None else sweep_cases(cases, thinking)
            specs.extend(
                CellSpec(
                    id=cell_id(row, model, case),
                    driver=row.driver,
                    expected_ingress=row.expected_ingress,
                    lane=row.lane,
                    connection_mode=row.connection_mode,
                    providers=row.providers,
                    key_file=row.key_file,
                    model=model,
                    tier=tier,
                    case=case,
                )
                for case in chosen
            )
    return tuple(specs)


def _descriptor_problem(fd: int) -> Optional[str]:
    info = os.fstat(fd)
    if not stat.S_ISREG(info.st_mode):
        return "not-a-file"
    if info.st_uid != os.geteuid():
        return "wrong-owner"
    if info.st_mode & INSECURE_MODE_BITS:
        return "insecure-mode"
    if info.st_size == 0:
        return "empty"
    return None


_CLOEXEC = getattr(os, "O_CLOEXEC", 0)
# O_NONBLOCK: opening a FIFO planted under the key's name would otherwise
# block until a writer appears; it is then refused as not-a-file. Reads
# from a regular file ignore the flag.
_KEY_FLAGS = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_NOCTTY | _CLOEXEC
# Group/other write on the key directory would let another user replace a
# key between the check and the read.
KEY_DIR_WRITE_BITS = 0o022


_KEY_DIR_REFUSALS = {
    nofollow.BAD_PATH: "bad-dir-path",
    nofollow.MISSING: "missing",
    nofollow.SYMLINK: "symlink",
    nofollow.NOT_A_DIRECTORY: "unreadable",
    nofollow.UNREADABLE: "unreadable",
}


def _key_dir_problem(dir_fd: int) -> Optional[str]:
    info = os.fstat(dir_fd)
    if info.st_uid != os.geteuid():
        return "wrong-owner"
    if info.st_mode & KEY_DIR_WRITE_BITS:
        return "bad-dir-mode"
    return None


def _open_key_in(dir_fd: int, name: str) -> Tuple[Optional[int], Optional[str]]:
    try:
        fd = os.open(name, _KEY_FLAGS, dir_fd=dir_fd)
    except FileNotFoundError:
        return None, "missing"
    except OSError as exc:
        return None, "symlink" if exc.errno == errno.ELOOP else "unreadable"
    try:
        problem = _descriptor_problem(fd)
    except OSError:
        problem = "unreadable"
    if problem is not None:
        os.close(fd)
        return None, problem
    return fd, None


def open_key_file(key_dir: str, name: str) -> Tuple[Optional[int], Optional[str]]:
    """(fd, None) when the key file is usable, else (None, detail token).

    The caller owns the returned descriptor and must close it; on every
    other path nothing is left open. Details: bad-name, bad-dir-path,
    missing, symlink, unreadable, not-a-file, wrong-owner, bad-dir-mode,
    insecure-mode, empty. The key directory is judged first, so a detail other than
    insecure-mode, empty or not-a-file may concern it rather than the key.
    Never reads the file's content."""
    if not KEY_FILE_RE.fullmatch(name):
        return None, "bad-name"
    dir_fd, problem = _open_key_dir(key_dir)
    if dir_fd is None:
        return None, problem
    try:
        return _open_key_in(dir_fd, name)
    finally:
        os.close(dir_fd)


def _open_key_dir(key_dir: str) -> Tuple[Optional[int], Optional[str]]:
    """(dir fd, None) when the key directory is usable, else (None, detail)."""
    if not key_dir:
        return None, "bad-dir-path"
    try:
        # nofollow.open_dir refuses a final `.` or `..`. abspath resolves
        # them lexically against the physical working directory (getcwd
        # never returns a symlink), so `.` is the real working directory and
        # `link/.` ends in `link`, which open_dir then refuses as a symlink.
        absolute = os.path.abspath(key_dir)
    except OSError:
        return None, "unreadable"
    try:
        dir_fd = nofollow.open_dir(absolute)
    except nofollow.DirRefused as refused:
        return None, _KEY_DIR_REFUSALS[refused.detail]
    try:
        problem = _key_dir_problem(dir_fd)
    except OSError:
        problem = "unreadable"
    if problem is not None:
        os.close(dir_fd)
        return None, problem
    return dir_fd, None


def key_dir_problem(key_dir: str) -> Optional[str]:
    """None when open_key_file would accept `key_dir` as a key directory;
    else the detail it would refuse it with."""
    dir_fd, problem = _open_key_dir(key_dir)
    if dir_fd is not None:
        os.close(dir_fd)
    return problem


def key_file_problem(key_dir: str, name: str) -> Optional[str]:
    """None when the key file is usable; else the NOT_RUN(credential) detail.
    Never reads the file's content."""
    fd, problem = open_key_file(key_dir, name)
    if fd is not None:
        os.close(fd)
    return problem


def _driver_missing(drivers_dir: str, driver: str) -> bool:
    path = os.path.join(drivers_dir, driver)
    return not (os.path.isfile(path) and os.access(path, os.X_OK))


def apply_holds(ledger: RunLedger, holds: Mapping[str, str]) -> RunLedger:
    """Mark every PENDING cell of a held lane NOT_RUN(held) with its
    lane's detail."""
    out = ledger
    for entry in ledger.entries:
        detail = holds.get(entry.spec.lane)
        if detail is not None and entry.state is CellState.PENDING:
            out = out.transition(entry.spec.id, CellState.NOT_RUN, reason=NotRunReason.HELD.value, detail=detail)
    return out


def preflight(ledger: RunLedger, paths: Paths, key_dir: str) -> RunLedger:
    """Mark every PENDING cell whose driver or key file cannot serve it
    NOT_RUN; a cell an earlier step already marked is left as it is."""
    driver_missing: Dict[str, bool] = {}
    key_problem: Dict[str, Optional[str]] = {}
    out = ledger
    for entry in ledger.entries:
        spec = entry.spec
        if entry.state is not CellState.PENDING:
            continue
        if spec.driver not in driver_missing:
            driver_missing[spec.driver] = _driver_missing(paths.drivers_dir, spec.driver)
        if driver_missing[spec.driver]:
            out = out.transition(spec.id, CellState.NOT_RUN, reason=NotRunReason.DRIVER.value, detail="missing")
            continue
        if spec.key_file is None:
            continue
        if spec.key_file not in key_problem:
            key_problem[spec.key_file] = key_file_problem(key_dir, spec.key_file)
        problem = key_problem[spec.key_file]
        if problem is not None:
            out = out.transition(spec.id, CellState.NOT_RUN, reason=NotRunReason.CREDENTIAL.value, detail=problem)
    return out


def file_sha256(path: str) -> str:
    with open(path, "rb") as handle:
        return hashlib.sha256(handle.read()).hexdigest()


def _file_digests(directory: str, stems: Iterable[str], suffix: str) -> Dict[str, str]:
    return {stem + suffix: file_sha256(os.path.join(directory, stem + suffix)) for stem in sorted(set(stems))}


def run_inputs(paths: Paths, specs: Optional[Sequence[CellSpec]] = None) -> RunInputs:
    models = tuple(ModelRow(**row) for _, row in lane_configs.read_models_tsv(paths.models_tsv))
    sources = lane_configs.read_model_sources(paths.model_sources_tsv, (m.lane for m in models))
    harness = HarnessPins(**harness_pins.read(paths.root))
    compiled = CompiledClients(**compiled_clients.read(paths.root))
    used = expand(paths, load_rows(paths)) if specs is None else specs
    return RunInputs(
        cells_sha256=file_sha256(paths.cells_tsv),
        models_sha256=file_sha256(paths.models_tsv),
        cases=tuple(c.case_id for c in load_cases(paths.cases_dir)),
        harness=harness,
        compiled_clients=compiled,
        models=models,
        model_sources=tuple(ModelSourceRow(*source) for source in sources.values()),
        image=None,
        only=(),
        case_files=_file_digests(paths.cases_dir, (s.case for s in used), CASE_SUFFIX),
        lane_configs=_file_digests(paths.config_dir, (s.lane for s in used), LANE_CONFIG_SUFFIX),
    )


# What run_inputs raises when a committed input it records cannot be read.
INPUT_ERRORS = (
    OSError,
    lane_configs.ParseError,
    harness_pins.HarnessPinsError,
    compiled_clients.CompiledClientsError,
)


def build_ledger(paths: Paths, key_dir: str) -> RunLedger:
    specs = expand(paths, load_rows(paths))
    ledger = RunLedger.new(run_inputs(paths, specs), specs)
    return preflight(apply_holds(ledger, read_holds(paths)), paths, key_dir)


def _parse_cli(argv: List[str]) -> Tuple[str, Dict[str, str]]:
    if not argv or argv[0] not in ("validate", "expand"):
        raise ValueError("usage: see the module docstring")
    opts: Dict[str, str] = {}
    rest = argv[1:]
    while rest:
        if rest[0] not in ("--root", "--key-dir") or len(rest) < 2:
            raise ValueError(f"unknown or incomplete option {rest[0]!r}")
        opts[rest[0][2:]] = rest[1]
        rest = rest[2:]
    if argv[0] == "expand" and "key-dir" not in opts:
        raise ValueError("expand requires --key-dir")
    return argv[0], opts


def main(argv: List[str]) -> int:
    try:
        command, opts = _parse_cli(argv)
    except ValueError as exc:
        print(f"matrix: {exc}", file=sys.stderr)
        return 2
    paths = Paths.from_root(opts.get("root", os.path.join(HERE, "..", "..")))
    try:
        if command == "validate":
            load_rows(paths)
        else:
            sys.stdout.write(build_ledger(paths, opts["key-dir"]).to_json())
    except MatrixError as exc:
        for failure in exc.failures:
            print(f"FAIL: {failure}")
        return 1
    except INPUT_ERRORS as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
