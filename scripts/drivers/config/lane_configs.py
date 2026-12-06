"""Structural checks over the committed driver lane configs.

Stdlib only, and no `tomllib`: CI's Python predates it. The reader below
accepts only the TOML subset the lane configs use -- table headers, bare
or double-quoted keys, and single-line values -- and rejects any other
line, so a construct it does not understand fails the check instead of
being silently skipped.

Usage:
  lane_configs.py wire-check RUNNER CONFIG...
  lane_configs.py weld MODELS_TSV CELLS_TSV CONFIG_DIR SOURCES_TSV PAID_LANES_TSV
  lane_configs.py regions CONFIG_DIR

read_model_sources(path, model_lanes) is the one reader of
scripts/wire_watch/model_sources.tsv: it returns {lane: ModelSource} or
raises ModelSourcesError naming every bad row. A row is
`lane, state, as_of, source, window`, one per models.tsv lane and none
for any other lane:
  state   refreshed (the lane's list came from a lookup) or hand (it did
          not); a hand row's window is hand-unverified, and a refreshed
          row names one of the other windows
  as_of   the date the list was taken, YYYY-MM-DD
  source  where the list came from (a public host and what was read or
          run there), in SOURCE_RE's characters only: letters, digits,
          space, `.`, `_`, `/`, `-`, starting with a letter or digit. That
          refuses a URL scheme, `user@host`, `key=value`, an ARN or
          `profile:name`, and an absolute or home path; a run of 12
          digits (an AWS account id) is refused too. The character set
          cannot tell a bare key from a word, so the lane config self-test
          also greps the committed file for key, profile and path shapes
  window  the support-window rule applied, one of WINDOWS

Each subcommand prints one `FAIL:` line per violation and exits 1 if
there was any, 0 otherwise; 2 is a usage or parse error.

The weld also holds two per-lane rules over the lane config:
  switch aliases  `switch-from` and `switch-target` appear in [aliases]
                  both or neither; each names a run-tier nickname of the
                  lane, and the two nicknames' providers differ in
                  `format`, so history written in one dialect is replayed
                  to another
  free only       a lane not in PAID_LANES_TSV (its `lane` column, found
                  by header name) runs no model on an openrouter.ai
                  provider unless its upstream is a non-empty id followed
                  by FREE_SUFFIX; a run model's provider whose `base_url`
                  is not a plain basic string with a plain host (a TOML
                  escape, a literal string, a host outside letters,
                  digits, `.` and `-`) is refused on such a lane
"""

import datetime
import os
import re
import sys
from typing import AbstractSet, Dict, Iterable, List, NamedTuple, Optional, Set, Tuple

Tables = Dict[str, Dict[str, str]]
Row = Tuple[int, Dict[str, str]]

TABLE_RE = re.compile(r"^\[([A-Za-z0-9_.-]+)\]$")
KEY_RE = re.compile(r'^("(?:[^"\\]|\\.)*"|[A-Za-z0-9_-]+)\s*=\s*(.+)$')
STRING_RE = re.compile(r'^"((?:[^"\\]|\\.)*)"\s*(?:#.*)?$')
# The one `cloud` spelling the lane configs use. Any other value of a
# `cloud` key fails the region check rather than being read loosely.
AWS_CLOUD_RE = re.compile(r'^\{\s*name\s*=\s*"aws"\s*,\s*region\s*=\s*"([^"\\]*)"\s*\}\s*(?:#.*)?$')

# Region scope per Bedrock lane: each lane is exercised in one region,
# and a config naming any other region would move the capture somewhere
# the wire watch never measured.
LANE_REGIONS = {
    "bedrock-invoke": "us-west-2",
    "bedrock-converse": "us-west-2",
    "bedrock-mantle": "us-east-1",
}

TSV_COLUMNS = ["lane", "nickname", "upstream", "tier", "family", "thinking"]
PRIMARY_TIER = "primary"
EXTRA_TIER = "extra"
LISTED_TIER = "listed"
TIERS = {PRIMARY_TIER, EXTRA_TIER, LISTED_TIER}
# The tiers a lane runs, each backed by a [models.*] table; a `listed` row
# is in the account's window but not run and has no table.
RUN_TIERS = {PRIMARY_TIER, EXTRA_TIER}
MAX_EXTRAS_PER_LANE = 6
FAMILY_RE = re.compile(r"^[a-z0-9-]+$")
THINKING = {"yes", "no"}

SOURCES_COLUMNS = ["lane", "state", "as_of", "source", "window"]
REFRESHED_STATE = "refreshed"
HAND_STATE = "hand"
STATES = {REFRESHED_STATE, HAND_STATE}
HAND_WINDOW = "hand-unverified"
WINDOWS = {"bedrock-lifecycle-active", "vendor-list", "codex-client-endpoint", HAND_WINDOW}
AS_OF_RE = re.compile(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}$")
SOURCE_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9 ._/-]*$")
ACCOUNT_ID_RE = re.compile(r"[0-9]{12}")

SWITCH_ALIASES = ("switch-from", "switch-target")
OPENROUTER_HOST = "openrouter.ai"
# The host of a `base_url`: what follows the scheme and any userinfo, up to
# a port, path, query or fragment. No urllib: the rig runner's import
# closure is held free of network modules.
URL_HOST_RE = re.compile(r"^[A-Za-z][A-Za-z0-9+.-]*://(?:[^/?#@]*@)?([^/?#:]*)")
PLAIN_HOST_RE = re.compile(r"^[A-Za-z0-9.-]+$")
FREE_SUFFIX = ":free"


class ParseError(Exception):
    pass


class ModelSourcesError(ParseError):
    def __init__(self, failures: List[str]) -> None:
        super().__init__("\n".join(failures))
        self.failures = tuple(failures)


class ModelSource(NamedTuple):
    lane: str
    state: str
    as_of: str
    source: str
    window: str


def read_config(path: str) -> Tables:
    """Return {table_name: {key: raw_value}} for the supported subset."""
    tables: Tables = {"": {}}
    current = ""
    with open(path, encoding="utf-8") as handle:
        for number, raw in enumerate(handle, start=1):
            line = raw.strip()
            if not line or line.startswith("#"):
                continue
            header = TABLE_RE.match(line)
            if header:
                current = header.group(1)
                if current in tables:
                    raise ParseError(f"{path}:{number}: duplicate table [{current}]")
                tables[current] = {}
                continue
            pair = KEY_RE.match(line)
            if not pair:
                raise ParseError(f"{path}:{number}: unsupported line: {line}")
            key = pair.group(1)
            if key.startswith('"'):
                key = key[1:-1]
            if key in tables[current]:
                raise ParseError(f"{path}:{number}: duplicate key {key!r}")
            tables[current][key] = pair.group(2).strip()
    return tables


def string_value(raw: str) -> Optional[str]:
    match = STRING_RE.match(raw)
    return match.group(1) if match else None


def model_tables(tables: Tables) -> Tables:
    prefix = "models."
    return {
        name[len(prefix):]: body
        for name, body in tables.items()
        if name.startswith(prefix) and "." not in name[len(prefix):]
    }


def read_lane_column(path: str) -> Set[str]:
    """The `lane` column, found by header name, of every row of a
    `#`-commented TSV (cells.tsv, paid_lanes.tsv). Only the header's `lane`
    column and each row's column count are checked here."""
    lanes: Set[str] = set()
    header: Optional[List[str]] = None
    with open(path, encoding="utf-8") as handle:
        for number, raw in enumerate(handle, start=1):
            line = raw.rstrip("\n")
            if line.startswith("#") or not line.strip():
                continue
            fields = line.split("\t")
            if header is None:
                if "lane" not in fields:
                    raise ParseError(f"{path}:{number}: header has no lane column: {fields}")
                header = fields
                continue
            if len(fields) != len(header):
                raise ParseError(f"{path}:{number}: expected {len(header)} columns, got {len(fields)}")
            lanes.add(fields[header.index("lane")])
    if header is None:
        raise ParseError(f"{path}: no header row")
    return lanes


def read_tsv_rows(path: str, columns: List[str]) -> List[Row]:
    """(line, row) for each data row of a `#`-commented TSV whose header is
    exactly `columns`."""
    rows: List[Row] = []
    header_seen = False
    with open(path, encoding="utf-8") as handle:
        for number, raw in enumerate(handle, start=1):
            line = raw.rstrip("\n")
            if line.startswith("#") or not line.strip():
                continue
            fields = line.split("\t")
            if not header_seen:
                if fields != columns:
                    raise ParseError(f"{path}:{number}: header must be {columns}, got {fields}")
                header_seen = True
                continue
            if len(fields) != len(columns):
                raise ParseError(f"{path}:{number}: expected {len(columns)} columns, got {len(fields)}")
            rows.append((number, dict(zip(columns, fields))))
    if not header_seen:
        raise ParseError(f"{path}: no header row")
    return rows


def read_models_tsv(path: str) -> List[Row]:
    return read_tsv_rows(path, TSV_COLUMNS)


def is_date(value: str) -> bool:
    if not AS_OF_RE.fullmatch(value):
        return False
    try:
        datetime.date.fromisoformat(value)
    except ValueError:
        return False
    return True


def source_row_failures(row: Dict[str, str]) -> List[str]:
    """What is wrong with one model_sources.tsv row's values, each
    failure starting with the column it names."""
    failures: List[str] = []
    state, window, source = row["state"], row["window"], row["source"]
    if state not in STATES:
        failures.append(f"state {state!r} not in {sorted(STATES)}")
    if not is_date(row["as_of"]):
        failures.append(f"as_of {row['as_of']!r} is not a YYYY-MM-DD date")
    if not source:
        failures.append("source is empty")
    elif not SOURCE_RE.fullmatch(source) or ACCOUNT_ID_RE.search(source):
        failures.append(f"source {source!r} must match {SOURCE_RE.pattern} and hold no 12-digit run")
    if not window:
        failures.append("window is empty")
    elif window not in WINDOWS:
        failures.append(f"window {window!r} not in {sorted(WINDOWS)}")
    elif state == HAND_STATE and window != HAND_WINDOW:
        failures.append(f"a hand list cannot claim window {window!r}; want {HAND_WINDOW!r}")
    elif state == REFRESHED_STATE and window == HAND_WINDOW:
        failures.append(f"a refreshed list must name its window, not {HAND_WINDOW!r}")
    return failures


def read_model_sources(path: str, model_lanes: Iterable[str]) -> Dict[str, ModelSource]:
    """{lane: ModelSource} from model_sources.tsv, exactly one row per lane
    in model_lanes (the models.tsv lanes). Raises ModelSourcesError naming
    every bad row, or ParseError for a bad header or column count."""
    wanted = set(model_lanes)
    failures: List[str] = []
    out: Dict[str, ModelSource] = {}
    lines: Dict[str, int] = {}
    for number, row in read_tsv_rows(path, SOURCES_COLUMNS):
        lane = row["lane"]
        problems = source_row_failures(row)
        if lane in lines:
            problems.append(f"duplicate lane {lane} (line {lines[lane]})")
        elif lane not in wanted:
            problems.append(f"lane {lane!r} has no models.tsv rows")
        lines.setdefault(lane, number)
        failures.extend(f"{path}:{number}: {p}" for p in problems)
        if not problems:
            out[lane] = ModelSource(lane, row["state"], row["as_of"], row["source"], row["window"])
    for lane in sorted(wanted - set(lines)):
        failures.append(f"{path}: no row for models.tsv lane {lane}")
    if failures:
        raise ModelSourcesError(failures)
    return out


SAMPLE_RATE_VAR = "ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN"
DAEMON_EXEC = 'exec "$ROUTECTL_BIN"'
ASSIGNMENT_RE = re.compile(r"^([A-Za-z_][A-Za-z0-9_]*)=(\S*)\s*\\$")


def daemon_env_assignments(runner: str) -> Dict[str, str]:
    """The NAME=value prefix of the runner's one daemon exec: the
    backslash-continued lines directly above `exec "$ROUTECTL_BIN"`."""
    with open(runner, encoding="utf-8") as handle:
        lines = [line.strip() for line in handle]
    execs = [i for i, line in enumerate(lines) if line.startswith(DAEMON_EXEC)]
    if len(execs) != 1:
        raise ParseError(f"{runner}: want exactly one '{DAEMON_EXEC}' line, found {len(execs)}")
    assignments: Dict[str, str] = {}
    index = execs[0] - 1
    while index >= 0:
        match = ASSIGNMENT_RE.match(lines[index])
        if not match:
            break
        assignments.setdefault(match.group(1), match.group(2))
        index -= 1
    return assignments


def check_wire_check(runner: str, paths: List[str]) -> List[str]:
    """Every lane's daemon checks every attempt: the runner assigns the
    sample-rate variable 1 on the daemon it boots for any lane, and no lane
    config carries the retired table, which would refuse to start."""
    failures: List[str] = []
    value = daemon_env_assignments(runner).get(SAMPLE_RATE_VAR)
    if value != "1":
        failures.append(f"{runner}: the daemon exec sets {SAMPLE_RATE_VAR} to {value!r}, want '1'")
    for path in paths:
        if "wire_check" in read_config(path):
            failures.append(f"{path}: carries a [wire_check] table, which routectl refuses at load")
    return failures


def glob_shadows(pattern: str, nickname: str) -> bool:
    return pattern.endswith("*") and nickname.startswith(pattern[:-1])


def check_lane_rows(lane: str, lane_rows: List[Row]) -> List[str]:
    """The per-lane selection rules over one lane's models.tsv rows: no
    nickname twice, no upstream run twice, at most MAX_EXTRAS_PER_LANE
    extras, and a family holds a second extra only once every family in
    the lane's rows (listed included) has the primary or an extra."""
    failures: List[str] = []
    nick_lines: Dict[str, int] = {}
    upstream_lines: Dict[str, int] = {}
    for number, row in lane_rows:
        nick = row["nickname"]
        if nick in nick_lines:
            failures.append(f"models.tsv:{number}: duplicate nickname {nick} on lane {lane} (line {nick_lines[nick]})")
        nick_lines.setdefault(nick, number)
        upstream = row["upstream"]
        if row["tier"] in RUN_TIERS and upstream in upstream_lines:
            failures.append(
                f"models.tsv:{number}: duplicate upstream {upstream} on lane {lane} (line {upstream_lines[upstream]})"
            )
        if row["tier"] in RUN_TIERS:
            upstream_lines.setdefault(upstream, number)

    extras: Dict[str, int] = {}
    for _, row in lane_rows:
        if row["tier"] == EXTRA_TIER:
            extras[row["family"]] = extras.get(row["family"], 0) + 1
    total = sum(extras.values())
    if total > MAX_EXTRAS_PER_LANE:
        failures.append(f"lane {lane}: {total} extras, at most {MAX_EXTRAS_PER_LANE}")

    covered = {row["family"] for _, row in lane_rows if row["tier"] in RUN_TIERS}
    uncovered = sorted({row["family"] for _, row in lane_rows} - covered)
    for family, count in sorted(extras.items()):
        if count > 1 and uncovered:
            failures.append(
                f"lane {lane}: family {family} holds {count} extras while {uncovered} have no primary or extra"
            )
    return failures


def model_row_failures(row: Dict[str, str]) -> List[str]:
    """What is wrong with one models.tsv row's tier, family and thinking,
    each failure starting with the column it names."""
    failures: List[str] = []
    if row["tier"] not in TIERS:
        failures.append(f"tier {row['tier']!r} not in {sorted(TIERS)}")
    if not FAMILY_RE.fullmatch(row["family"]):
        failures.append(f"family {row['family']!r} must match {FAMILY_RE.pattern}")
    if row["thinking"] not in THINKING:
        failures.append(f"thinking {row['thinking']!r} not in {sorted(THINKING)}")
    return failures


def primary_failures(lane: str, rows: Iterable[Dict[str, str]]) -> List[str]:
    """`lane`'s models.tsv rows hold exactly one primary."""
    primaries = sorted(row["nickname"] for row in rows if row["tier"] == PRIMARY_TIER)
    if len(primaries) == 1:
        return []
    return [f"lane {lane}: want exactly one primary, got {primaries}"]


def check_lane_weld(lane: str, config_path: str, lane_rows: List[Row], is_paid: bool) -> List[str]:
    failures = check_lane_rows(lane, lane_rows)
    tables = read_config(config_path)
    models = model_tables(tables)
    tsv_by_nick: Dict[str, Row] = {}
    for number, row in lane_rows:
        tsv_by_nick.setdefault(row["nickname"], (number, row))
    run_nicks = {nick for nick, (_, row) in tsv_by_nick.items() if row["tier"] in RUN_TIERS}

    for nick in sorted(set(models) - set(tsv_by_nick)):
        failures.append(f"{config_path}: [models.{nick}] has no models.tsv row on lane {lane}")
    for nick in sorted(run_nicks - set(models)):
        number = tsv_by_nick[nick][0]
        failures.append(f"models.tsv:{number}: {nick} has no [models.{nick}] in {config_path}")
    listed_nicks = {nick for nick, (_, row) in tsv_by_nick.items() if row["tier"] == LISTED_TIER}
    for nick in sorted(listed_nicks & set(models)):
        number = tsv_by_nick[nick][0]
        failures.append(f"models.tsv:{number}: {nick} is listed but has [models.{nick}] in {config_path}")

    for nick in sorted(set(models) & run_nicks):
        number, row = tsv_by_nick[nick]
        configured = string_value(models[nick].get("upstream", ""))
        if configured != row["upstream"]:
            failures.append(
                f"models.tsv:{number}: {nick} upstream {row['upstream']!r} != config {configured!r}"
            )

    for nick, (number, row) in sorted(tsv_by_nick.items()):
        failures.extend(f"models.tsv:{number}: {failure}" for failure in model_row_failures(row))

    failures.extend(primary_failures(lane, (row for _, row in tsv_by_nick.values())))
    primaries = sorted(n for n, (_, r) in tsv_by_nick.items() if r["tier"] == PRIMARY_TIER)

    aliases = tables.get("aliases", {})
    default = string_value(aliases.get("default", ""))
    if len(primaries) == 1 and default != primaries[0]:
        failures.append(f"{config_path}: [aliases] default is {default!r}, want primary {primaries[0]!r}")

    for pattern in sorted(aliases):
        for nick in sorted(models):
            if glob_shadows(pattern, nick):
                failures.append(f"{config_path}: alias glob {pattern!r} shadows nickname {nick!r}")
    failures.extend(switch_alias_failures(lane, config_path, tables, run_nicks))
    if not is_paid:
        failures.extend(free_only_failures(lane, config_path, tables, run_nicks))
    return failures


def model_provider(tables: Tables, nick: str) -> Tuple[Optional[str], Dict[str, str]]:
    """The provider name [models.<nick>] names, and that provider's table
    ({} when the lane config has none)."""
    name = string_value(model_tables(tables).get(nick, {}).get("provider", ""))
    return name, tables.get(f"providers.{name}", {}) if name else {}


def switch_alias_failures(lane: str, config_path: str, tables: Tables, run_nicks: Set[str]) -> List[str]:
    """`switch-from` and `switch-target` are both present or both absent;
    each names a run-tier nickname, and their providers' formats differ."""
    aliases = tables.get("aliases", {})
    present = [name for name in SWITCH_ALIASES if name in aliases]
    if not present:
        return []
    where = f"{config_path}: lane {lane}"
    if len(present) == 1:
        missing = next(name for name in SWITCH_ALIASES if name not in aliases)
        return [f"{where}: alias {present[0]!r} without {missing!r}; a lane sets both or neither"]
    failures: List[str] = []
    formats: Dict[str, Optional[str]] = {}
    for name in SWITCH_ALIASES:
        target = string_value(aliases[name])
        if target not in run_nicks:
            failures.append(f"{where}: alias {name!r} targets {target!r}, which is not a primary or extra nickname")
            continue
        provider, body = model_provider(tables, target)
        formats[name] = string_value(body.get("format", ""))
        if not formats[name]:
            failures.append(f"{where}: alias {name!r} target {target!r} has no provider format (provider {provider!r})")
    if failures:
        return failures
    if formats[SWITCH_ALIASES[0]] == formats[SWITCH_ALIASES[1]]:
        failures.append(
            f"{where}: aliases {SWITCH_ALIASES[0]!r} and {SWITCH_ALIASES[1]!r} share format "
            f"{formats[SWITCH_ALIASES[0]]!r}; the switch must cross formats"
        )
    return failures


def base_url_host(provider: Dict[str, str]) -> Optional[str]:
    """The provider's `base_url` host, lowercased and without a trailing
    dot; "" when it sets no `base_url`. None when the value cannot be read
    as a plain host: string_value() returns the raw text between the
    quotes, so a TOML escape would hide the host routectl decodes."""
    raw = provider.get("base_url")
    if raw is None:
        return ""
    value = string_value(raw)
    if value is None or "\\" in value:
        return None
    match = URL_HOST_RE.match(value)
    if not match or not PLAIN_HOST_RE.match(match.group(1)):
        return None
    return match.group(1).lower().rstrip(".")


def is_openrouter_host(host: str) -> bool:
    return host == OPENROUTER_HOST or host.endswith("." + OPENROUTER_HOST)


def is_free_upstream(upstream: str) -> bool:
    return upstream.endswith(FREE_SUFFIX) and len(upstream) > len(FREE_SUFFIX)


def free_only_failures(lane: str, config_path: str, tables: Tables, run_nicks: Set[str]) -> List[str]:
    """Every run-tier model on an openrouter.ai provider runs a non-empty
    id followed by FREE_SUFFIX, and every run-tier model's provider has a
    readable `base_url` host. The caller applies this to free lanes only."""
    failures: List[str] = []
    models = model_tables(tables)
    for nick in sorted(run_nicks & set(models)):
        provider, body = model_provider(tables, nick)
        host = base_url_host(body)
        if host is None:
            failures.append(
                f"{config_path}: lane {lane} is not a paid lane, so {nick}'s provider {provider!r} needs a "
                f"base_url with a plain host (no TOML escape), got {body.get('base_url')!r}"
            )
            continue
        upstream = string_value(models[nick].get("upstream", "")) or ""
        if is_openrouter_host(host) and not is_free_upstream(upstream):
            failures.append(
                f"{config_path}: lane {lane} is not a paid lane, so {nick} on openrouter.ai provider "
                f"{provider!r} must run a {FREE_SUFFIX!r} upstream, got {upstream!r}"
            )
    return failures


def check_weld(
    tsv_path: str, cells_path: str, config_dir: str, sources_path: str, paid_lanes: AbstractSet[str]
) -> List[str]:
    """Every cells.tsv lane has models.tsv rows welded to its lane config,
    models.tsv names no lane cells.tsv does not, and model_sources.tsv has
    one well-formed row per models.tsv lane. paid_lanes is the lane column
    of paid_lanes.tsv; only a lane outside it is held to free models."""
    rows = read_models_tsv(tsv_path)
    lanes = read_lane_column(cells_path)
    failures: List[str] = []
    by_lane: Dict[str, List[Row]] = {}
    for number, row in rows:
        by_lane.setdefault(row["lane"], []).append((number, row))
    for lane in sorted(set(by_lane) - lanes):
        failures.append(f"models.tsv: lane {lane!r} is not a cells.tsv lane")
    for lane in sorted(lanes):
        config_path = os.path.join(config_dir, lane + ".toml")
        if not os.path.isfile(config_path):
            failures.append(f"{config_path}: missing")
            continue
        if lane not in by_lane:
            failures.append(f"models.tsv: no rows for lane {lane}")
        failures.extend(check_lane_weld(lane, config_path, by_lane.get(lane, []), lane in paid_lanes))
    try:
        read_model_sources(sources_path, by_lane)
    except ModelSourcesError as error:
        failures.extend(error.failures)
    return failures


def cloud_region(raw: str) -> Optional[str]:
    match = AWS_CLOUD_RE.match(raw)
    return match.group(1) if match else None


def check_regions(config_dir: str) -> List[str]:
    """Every `cloud` of a Bedrock lane config names the lane's region. A
    `cloud` value off the one supported spelling fails, and so does a
    config with no `cloud` at all."""
    failures: List[str] = []
    for lane, want in sorted(LANE_REGIONS.items()):
        path = os.path.join(config_dir, lane + ".toml")
        if not os.path.isfile(path):
            failures.append(f"{path}: missing")
            continue
        clouds = [
            (table, body["cloud"])
            for table, body in read_config(path).items()
            if "cloud" in body
        ]
        if not clouds:
            failures.append(f"{path}: names no cloud region")
        for table, raw in clouds:
            region = cloud_region(raw)
            if region is None:
                failures.append(f"{path}: [{table}] cloud is not {{ name = \"aws\", region = \"...\" }}")
            elif region != want:
                failures.append(f"{path}: [{table}] region {region!r}, lane allows only {want!r}")
    return failures


def main(argv: List[str]) -> int:
    if len(argv) < 2:
        print(__doc__, file=sys.stderr)
        return 2
    command, args = argv[1], argv[2:]
    try:
        if command == "wire-check" and len(args) >= 2:
            failures = check_wire_check(args[0], args[1:])
        elif command == "weld" and len(args) == 5:
            failures = check_weld(args[0], args[1], args[2], args[3], read_lane_column(args[4]))
        elif command == "regions" and len(args) == 1:
            failures = check_regions(args[0])
        else:
            print(__doc__, file=sys.stderr)
            return 2
    except (OSError, ParseError) as error:
        print(f"ERROR: {error}", file=sys.stderr)
        return 2
    for failure in failures:
        print(f"FAIL: {failure}")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
