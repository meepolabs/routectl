//! Fixture file format: `meta.json`, ingress / outgoing request
//! bodies + headers (always required), and optional upstream / egress
//! response bodies + headers whose presence is read from the directory
//! listing -- `meta.json` carries no file-presence flags. The
//! filesystem is the only record of which optional files exist, so
//! there is no second copy of that fact to disagree with it.
//!
//! Every file read here is also refused if it ends with routectl's own
//! trace truncation marker (see [`truncation_marker`]) -- a clipped body
//! is a prefix of the wire body and would diff as drift.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// Error returned by the fixture loader. Carries the file path that
/// failed so callers can name it in test output.
#[derive(Debug, Error)]
pub enum ReplayError {
    #[error("io error reading {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("json parse error in {path}: {source}")]
    Json {
        path: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("missing required file: {0}")]
    MissingFile(String),
    #[error("invalid header file format in {path}: expected array of [name, value] pairs")]
    InvalidHeaderFormat { path: String },
    #[error(
        "unsupported fixture schema_version {found} in {path}: this loader reads major {supported}"
    )]
    UnsupportedSchemaVersion {
        path: String,
        found: u32,
        supported: u32,
    },
    #[error(
        "{path} ends with routectl's own trace truncation marker `{marker}`: the capture was \
         clipped by the trace body cap, so this file is a prefix of the wire body, not the \
         wire body -- recapture with a larger ROUTECTL_TRACE_BODY_BYTES"
    )]
    TruncatedBody { path: String, marker: String },
}

impl ReplayError {
    /// A bounded rendering: the fixture file's own name (never the full
    /// path, whose directories are the caller's), plus the io `ErrorKind`,
    /// the JSON error class and position, the schema integers or
    /// routectl's own truncation marker. Never the inner error's Display,
    /// since a serde type error quotes the rejected `meta.json` value.
    pub fn class(&self) -> String {
        match self {
            Self::Io { path, source } => {
                format!(
                    "io error reading {} ({:?})",
                    file_label(path),
                    source.kind()
                )
            }
            Self::Json { path, source } => {
                format!(
                    "json parse error in {}: {}",
                    file_label(path),
                    json_error_class(source)
                )
            }
            Self::MissingFile(path) => format!("missing required file: {}", file_label(path)),
            Self::InvalidHeaderFormat { path } => format!(
                "invalid header file format in {}: expected array of [name, value] pairs",
                file_label(path)
            ),
            Self::UnsupportedSchemaVersion {
                path,
                found,
                supported,
            } => format!(
                "unsupported fixture schema_version {found} in {}: this loader reads major \
                 {supported}",
                file_label(path)
            ),
            Self::TruncatedBody { path, marker } => format!(
                "{} ends with routectl's own trace truncation marker `{marker}`",
                file_label(path)
            ),
        }
    }
}

/// The file names a fixture directory may hold, the only ones a load
/// error names. The loader builds every path it reports from a fixture
/// directory and one of these.
const FIXTURE_FILE_NAMES: &[&str] = &[
    META_JSON,
    INGRESS_BODY,
    INGRESS_HEADERS,
    OUTGOING_BODY,
    OUTGOING_HEADERS,
    UPSTREAM_BODY,
    UPSTREAM_HEADERS,
    EGRESS_BODY,
    EGRESS_HEADERS,
];

/// The last component of a path a load error carries: one of
/// [`FIXTURE_FILE_NAMES`], or `<file len=N>` (N in bytes) for anything
/// else.
fn file_label(path: &str) -> String {
    let name = Path::new(path)
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    FIXTURE_FILE_NAMES
        .iter()
        .find(|known| **known == name)
        .map_or_else(
            || format!("<file len={}>", name.len()),
            |known| (*known).to_string(),
        )
}

/// Longest fixture directory name a diagnostic prints, in bytes.
pub const MAX_FIXTURE_NAME_BYTES: usize = 255;

/// Longest request id the capture rig names a live-box directory by.
const MAX_REQUEST_ID_BYTES: usize = 128;

/// Separator between the three tokens of a driver fixture leaf,
/// `<case_id>__<driver>__<config_variant>`.
pub const LEAF_SEP: &str = "__";

/// Whether `token` matches the rig's leaf-token grammar,
/// `^[a-z0-9]+([.-][a-z0-9]+)*$`: runs of ASCII lowercase letters and
/// digits joined by single `.` or `-`.
pub fn is_leaf_token(token: &str) -> bool {
    token.split(['.', '-']).all(|run| {
        !run.is_empty()
            && run
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    })
}

/// The directory names a corpus root holds, by how the capture rig
/// writes them there. A walk tags each fixture with its root's form, and
/// only a name of that form prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameForm {
    /// The flat live-box root: one directory per request, named by its
    /// request id, `^[0-9a-f-]{1,128}$`.
    RequestId,
    /// The driver root: `<case_id>__<driver>__<config_variant>` leaves,
    /// three [`is_leaf_token`] tokens joined by [`LEAF_SEP`], at most
    /// [`MAX_FIXTURE_NAME_BYTES`] bytes.
    DriverLeaf,
}

/// Whether `name` is a directory name the capture rig writes in a root
/// whose names take `form`.
pub fn is_rig_fixture_name(name: &str, form: NameForm) -> bool {
    if name.is_empty() || name.len() > MAX_FIXTURE_NAME_BYTES {
        return false;
    }
    match form {
        NameForm::RequestId => {
            name.len() <= MAX_REQUEST_ID_BYTES
                && name
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-'))
        }
        NameForm::DriverLeaf => {
            let tokens: Vec<&str> = name.split(LEAF_SEP).collect();
            tokens.len() == 3 && tokens.iter().all(|t| is_leaf_token(t))
        }
    }
}

/// A fixture directory name as diagnostics print it. A name of the form
/// the capture rig writes in its root ([`is_rig_fixture_name`]) prints as
/// is, because it is how a contributor finds the failing fixture and
/// carries no captured content. Any other name prints as
/// `<fixture #k len=N>`: k is the directory's 1-based position in the
/// sorted corpus walk (`position`, see [`child_dirs`]) and N its length in
/// bytes. Without a walk position it prints as `<fixture len=N>`.
pub fn fixture_label(name: &str, form: NameForm, position: Option<usize>) -> String {
    if is_rig_fixture_name(name, form) {
        return name.to_string();
    }
    match position {
        Some(k) => format!("<fixture #{k} len={}>", name.len()),
        None => format!("<fixture len={}>", name.len()),
    }
}

/// A bounded class for a JSON parse failure: the category and position.
/// Never the Display text, which can quote the offending value.
pub fn json_error_class(err: &serde_json::Error) -> String {
    format!(
        "json {:?} error at line {} column {}",
        err.classify(),
        err.line(),
        err.column()
    )
}

/// Fixture-format major version this loader reads. The integer IS the
/// major: a format change that an existing fixture cannot satisfy bumps
/// it, and `read_meta` refuses any other value outright rather than
/// half-loading a shape it does not understand.
///
/// # The compatibility rule: no minor, ever -- recapture IS the migration
///
/// 1. ADDING AN OPTIONAL KEY is the only evolution permitted at a fixed
///    major. This loader ignores keys it does not know ([`FixtureMeta`]
///    carries no `deny_unknown_fields`) and every additive field carries
///    `#[serde(default)]`, so a checkout that writes a new key stays
///    readable by a checkout that has never heard of it. A consumer that
///    NEEDS a key refuses the individual fixture lacking it -- the
///    posture already documented on `lane` / `case_id` / `client` /
///    `config_sha` -- rather than the loader refusing the corpus.
/// 2. ANYTHING ELSE bumps this integer, and the bumping change
///    RECAPTURES the committed driver corpus in the same commit. Driver
///    fixtures are synthetic and reproducible by construction, so a
///    single tree never holds a mixed-major committed corpus. That is
///    why `read_meta` gates on `!=` and NOT on `>`: a fixture at a LOWER
///    major is a directory shape this loader cannot read either, and
///    half-loading it is the exact failure the gate exists to prevent.
///    Do not weaken the comparison.
/// 3. THERE IS NO MINOR, of any spelling. A second integer replicated
///    across `scripts/capture_fixtures.sh`, this constant and
///    `docs/REPLAY-FIXTURES.md` with nothing enforcing it reads as a
///    guarantee and is not one. Recapture under clause 2 is the whole
///    migration story.
///
/// The live-box corpus is EXEMPT from clause 2 and cannot be
/// recaptured, which is why [`default_schema_version`] returns the
/// literal 1 instead of tracking this constant.
///
/// Both directions of the gate are pinned by tests:
/// `loader_accepts_a_fixture_whose_meta_carries_an_unknown_key`
/// (clause 1's tolerance),
/// `loader_rejects_a_fixture_at_an_unknown_schema_major` and
/// `loader_rejects_a_fixture_below_the_current_schema_major`
/// (clause 2's `!=`).
pub const FIXTURE_SCHEMA_VERSION: u32 = 1;

/// Implicit major for a fixture captured before `schema_version` was
/// written. Captures predating the key are major 1 by definition -- the
/// key was introduced alongside purely ADDITIVE fields, so a
/// pre-versioning directory is a valid major-1 fixture with those fields
/// absent.
pub const fn default_schema_version() -> u32 {
    // The literal 1, deliberately NOT `FIXTURE_SCHEMA_VERSION`. This is a
    // historical fact about captures that predate the key; the constant is
    // what THIS loader reads. They are equal only coincidentally, while the
    // current major is still 1. Tracking the constant would make every
    // pre-versioning fixture claim whatever major the loader happens to
    // read, so a future bump would silently mis-read that corpus instead of
    // letting `read_meta`'s gate refuse it.
    1
}

/// Client identity that produced the captured ingress request. Pinned
/// because a client's wire shape varies by version AND by how it reaches
/// routectl: Claude Code sends `role:"system"` turns in `messages[]`
/// through a MITM front proxy but inlines the same content as
/// system-reminder text with zero system turns in base-url mode, so an
/// unpinned mode makes a cross-mode comparison read as drift.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FixtureClient {
    #[serde(default)]
    pub name: String,
    /// Driver script that ran the client, by its basename under
    /// `scripts/drivers/` (`claude-code`, `claude-code-print`). Separate
    /// from the user-agent-derived [`FixtureClient::name`] because two
    /// drivers can run one binary under one user-agent. The second token of
    /// a driver fixture's landing directory name; empty on a live-box
    /// capture and on any fixture predating the key.
    #[serde(default)]
    pub driver: String,
    /// Version the client SELF-REPORTED on the wire, parsed by the
    /// capture rig out of the ingress `user-agent`. Client-controlled,
    /// which is why [`FixtureClient::binary_version`] exists beside it.
    #[serde(default)]
    pub version: String,
    /// Version the DRIVER read off the running client binary, forwarded
    /// through the runner before the run workspace was removed. Empty on a
    /// live-box capture (no binary to interrogate) and on any fixture
    /// predating the key -- additive, so absence loads rather than
    /// refusing.
    ///
    /// Two independent reads of one client's version. A DISAGREEMENT is
    /// refused at the promotion boundaries
    /// (`scripts/drivers/lib/client_version.py`), so a committed fixture
    /// carrying both has had them reconciled; the loader stores the string
    /// and compares nothing, the same posture it holds on `wire_pattern`.
    #[serde(default)]
    pub binary_version: String,
    #[serde(default)]
    pub connection_mode: String,
}

/// Mirror of the `meta.json` schema documented in
/// `docs/REPLAY-FIXTURES.md`. There is exactly ONE schema: every key the
/// capture rig writes and this struct reads is that schema, and the
/// struct carries no key the rig does not produce.
///
/// File presence is NOT part of it. Which optional response files exist
/// is read from the directory listing (see [`read_optional_response`]);
/// the rig's tmp-then-rename promotion already makes a fixture directory
/// all-or-nothing, so a second copy of that fact in `meta.json` could
/// only ever disagree with the filesystem.
///
/// BACKWARD COMPATIBILITY, decided deliberately: the loader TOLERATES a
/// fixture captured before this schema settled. The fields added here
/// (`lane`, `case_id`, `client`, `config_sha`, `wire_pattern`,
/// `config_variant`, `client_config_sha`, and `schema_version` itself)
/// are additive, so `#[serde(default)]` lets the
/// existing
/// per-contributor corpus keep loading -- which is the point, since a
/// clean break would zero out the only wire evidence anyone has on disk
/// and there is no way to recapture a past session. Tolerance here is
/// not permission to run an unpinned fixture through a GATED comparison:
/// a consumer that needs a pinned lane, case, client or config refuses
/// the individual fixture that lacks it. `schema_version` is the one
/// hard gate, because a major bump means the directory shape itself
/// changed and no per-field default can rescue it.
///
/// This struct also deliberately carries no `deny_unknown_fields`: an
/// unknown key is IGNORED, which is clause 1 of the compatibility rule
/// stated on [`FIXTURE_SCHEMA_VERSION`]. That rule governs how this
/// schema may evolve; read it there rather than inferring it from the
/// per-field defaults below.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixtureMeta {
    /// Fixture-format major. Absent means major 1 (pre-versioning).
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// Egress provider kind in the `PROVIDER_KIND` vocabulary of
    /// `routectl-providers` (`anthropic`, not `anthropic-api`). Kept
    /// distinct from `lane`, which normalizes the same concept into the
    /// config vocabulary.
    ///
    /// This is also the api-shape carrier: `lane` collapses
    /// `bedrock-invoke` and `bedrock-converse` onto one token, and this
    /// raw value is what still tells the two apart. There is no separate
    /// `api_shape` field for that reason.
    pub provider_kind: String,
    /// Egress lane token in the `kind_str()` vocabulary of
    /// `ProviderEntry` (`anthropic-api`, `openai-compat`,
    /// `openai-responses`, `bedrock`, `gemini`) -- the vocabulary the
    /// lane contract derives a lane's class from. Normalized at WRITE
    /// time by the capture rig; empty on a pre-versioning fixture.
    #[serde(default)]
    pub lane: String,
    /// Ingress dialect that parsed the inbound body, in the vocabulary
    /// of `IngressAdapter::id()` (`anthropic`, `openai`,
    /// `openai-responses`) -- so a consumer dispatches on this value
    /// with no mapping table. EMPTY when the capture could not extract
    /// the token, never a sentinel word outside that vocabulary.
    #[serde(default)]
    pub ingress_kind: String,
    /// Stable identifier for the SCENARIO this fixture captures, as
    /// opposed to the one-off request id. A rerun of the same case
    /// re-lands on the same identity, so it either matches or diffs.
    /// Empty on a request-id-keyed pre-versioning fixture.
    #[serde(default)]
    pub case_id: String,
    /// Hash of the config in force at capture time. A rerun under a
    /// drifted config would otherwise read as client drift. Empty when
    /// the capture ran against an ad-hoc local config.
    #[serde(default)]
    pub config_sha: String,
    /// Wire shape the driven case claims to cover, in the closed
    /// vocabulary of `WIRE_PATTERNS` in
    /// `scripts/drivers/lib/validate_case.py`. Derived from the case file
    /// by the driver runner, so it records which shape a fixture was
    /// captured FOR -- information that exists nowhere else on disk.
    /// Empty on a live-box capture, which cannot observe it, and on any
    /// fixture predating the key.
    #[serde(default)]
    pub wire_pattern: String,
    /// Stem of the committed lane config a driver run booted
    /// (`scripts/drivers/config/<stem>.toml`), which fixes egress, api
    /// shape and connection mode. The third token of a driver fixture's
    /// landing directory name; empty on a live-box capture and on any
    /// fixture predating the key.
    #[serde(default)]
    pub config_variant: String,
    /// sha256 of the committed driver script `scripts/drivers/<driver>.sh`
    /// (the script only, not `lib/`). Empty on a live-box capture, when no
    /// committed script carried the recorded name, and on any fixture
    /// captured before the rig recorded it.
    #[serde(default)]
    pub client_config_sha: String,
    #[serde(default)]
    pub client: FixtureClient,
    pub stream: bool,
    /// Post-alias provider model id; populated by the capture rig.
    /// Optional so older fixtures (and the loader's unit tests) load
    /// without a forced rewrite.
    #[serde(default)]
    pub model: Option<String>,
    /// Workspace package version stamped by `capture_fixtures.sh`.
    /// Purely informational triage aid -- NOT a compatibility signal.
    /// `schema_version` is the only field the loader gates on.
    #[serde(default)]
    pub routectl_version: Option<String>,
}

/// One loaded fixture. Body files are parsed as JSON for the request
/// halves and kept as raw bytes for the response halves so SSE streams
/// survive the round-trip.
#[derive(Debug, Clone)]
pub struct Fixture {
    pub name: String,
    /// The directory's 1-based position in the sorted corpus walk that
    /// loaded it; `None` for a fixture loaded on its own.
    pub position: Option<usize>,
    /// The name form of the root the fixture was walked from;
    /// [`NameForm::RequestId`] for a fixture loaded on its own.
    pub name_form: NameForm,
    pub ingress_request: Value,
    pub ingress_request_headers: Vec<(String, String)>,
    pub outgoing_request: Value,
    pub outgoing_request_headers: Vec<(String, String)>,
    /// Empty when `upstream_response.json` is absent from the directory.
    pub upstream_response_bytes: Vec<u8>,
    /// Empty when `upstream_response.headers.json` is absent.
    pub upstream_response_headers: Vec<(String, String)>,
    /// Empty when `egress_response.json` is absent from the directory.
    pub egress_response_bytes: Vec<u8>,
    /// Empty when `egress_response.headers.json` is absent.
    pub egress_response_headers: Vec<(String, String)>,
    pub meta: FixtureMeta,
}

impl Fixture {
    /// The fixture's name as diagnostics print it; see [`fixture_label`].
    pub fn label(&self) -> String {
        fixture_label(&self.name, self.name_form, self.position)
    }
}

/// File names expected inside a fixture directory.
pub const META_JSON: &str = "meta.json";
pub const INGRESS_BODY: &str = "ingress_request.json";
pub const INGRESS_HEADERS: &str = "ingress_request.headers.json";
pub const OUTGOING_BODY: &str = "outgoing_request.json";
pub const OUTGOING_HEADERS: &str = "outgoing_request.headers.json";
pub const UPSTREAM_BODY: &str = "upstream_response.json";
pub const UPSTREAM_HEADERS: &str = "upstream_response.headers.json";
pub const EGRESS_BODY: &str = "egress_response.json";
pub const EGRESS_HEADERS: &str = "egress_response.headers.json";

/// Load one fixture directory. The directory's last path component
/// becomes `Fixture.name`. Validation rules are documented in
/// `docs/REPLAY-FIXTURES.md`.
pub fn load_fixture(dir: &Path) -> Result<Fixture, ReplayError> {
    let name = dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let meta = read_meta(dir)?;

    let ingress_request = read_required_json(dir, INGRESS_BODY)?;
    let ingress_request_headers = read_required_headers(dir, INGRESS_HEADERS)?;
    let outgoing_request = read_required_json(dir, OUTGOING_BODY)?;
    let outgoing_request_headers = read_required_headers(dir, OUTGOING_HEADERS)?;
    let (upstream_response_bytes, upstream_response_headers) =
        read_optional_response(dir, UPSTREAM_BODY, UPSTREAM_HEADERS)?;
    let (egress_response_bytes, egress_response_headers) =
        read_optional_response(dir, EGRESS_BODY, EGRESS_HEADERS)?;

    Ok(Fixture {
        name,
        position: None,
        name_form: NameForm::RequestId,
        ingress_request,
        ingress_request_headers,
        outgoing_request,
        outgoing_request_headers,
        upstream_response_bytes,
        upstream_response_headers,
        egress_response_bytes,
        egress_response_headers,
        meta,
    })
}

/// Result of walking a fixture corpus: the fixtures that loaded cleanly
/// plus the count that were skipped (parse error, missing required file,
/// unsupported schema major). A degraded corpus -- e.g. one truncated by
/// a log line-length limit at capture time -- thins `fixtures` while
/// `skipped` rises, so the run's coverage is visible rather than silent.
///
/// `fixtures.len() + skipped` is the number of ENTRIES WALKED, which is
/// the only honest answer to "did this corpus hold anything". A caller
/// keying an emptiness note on `fixtures.len()` alone reports a corpus
/// of broken fixtures as an ABSENT corpus, which is the loudest fact on
/// disk reported as the quietest.
#[derive(Debug, Default)]
pub struct LoadedCorpus {
    pub fixtures: Vec<Fixture>,
    pub skipped: usize,
    /// The line logged for each unloadable entry, in walk order.
    pub skip_lines: Vec<String>,
}

impl LoadedCorpus {
    /// Entries the walk considered: loaded plus unloadable.
    pub const fn entries_walked(&self) -> usize {
        self.fixtures.len() + self.skipped
    }
}

/// Immediate non-dot subdirectories of `parent`, sorted by the bytes of
/// the bare name. A symlink to a directory counts, because `is_dir`
/// follows links; other non-directory entries (`README.md`, `.gitkeep`, a
/// dangling link) are skipped. This order is the walk position a
/// `<fixture #k ...>` label names. Filesystem-level errors reading
/// `parent` itself propagate.
fn child_dirs(parent: &Path) -> Result<Vec<PathBuf>, ReplayError> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let read = fs::read_dir(parent).map_err(|e| ReplayError::Io {
        path: parent.display().to_string(),
        source: e,
    })?;
    for entry in read {
        let entry = entry.map_err(|e| ReplayError::Io {
            path: parent.display().to_string(),
            source: e,
        })?;
        let path = entry.path();
        let file_name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if file_name.starts_with('.') {
            continue;
        }
        if !path.is_dir() {
            continue;
        }
        dirs.push(path);
    }
    dirs.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    Ok(dirs)
}

/// Load every directory in `dirs` as a fixture. One that fails to load
/// (malformed `meta.json` or body JSON, missing required file,
/// unsupported schema major) is logged to stderr naming the directory
/// through [`fixture_label`] and the error class ([`ReplayError::class`]),
/// counted in
/// `LoadedCorpus.skipped`, and skipped rather
/// than aborting the whole corpus -- so one bad fixture cannot blind the
/// run to every other fixture's regression signal. A final summary line
/// reports loaded vs skipped so a thin corpus is visible.
fn load_all(dirs: Vec<PathBuf>, name_form: NameForm) -> LoadedCorpus {
    let mut fixtures = Vec::with_capacity(dirs.len());
    let mut skip_lines = Vec::new();
    for (index, dir) in dirs.into_iter().enumerate() {
        let position = Some(index + 1);
        match load_fixture(&dir) {
            Ok(f) => fixtures.push(Fixture {
                position,
                name_form,
                ..f
            }),
            Err(e) => {
                let name = dir
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                let line = format!(
                    "[replay] skipping unloadable fixture `{}`: {}",
                    fixture_label(&name, name_form, position),
                    e.class(),
                );
                eprintln!("{line}");
                skip_lines.push(line);
            }
        }
    }
    let skipped = skip_lines.len();
    eprintln!(
        "[replay] corpus: loaded {}, skipped {} (parse errors / malformed fixtures)",
        fixtures.len(),
        skipped,
    );
    LoadedCorpus {
        fixtures,
        skipped,
        skip_lines,
    }
}

/// Walk `canon_root` for fixture subdirectories ONE level deep: this is
/// the LIVE-BOX corpus shape, which is flat and request-id-keyed.
/// Loading, skipping, and reporting follow [`load_all`]; filesystem-level
/// errors reading `canon_root` itself propagate as `Err`.
///
/// The driver corpus is keyed `<lane>/<leaf>` and needs
/// [`discover_driver_fixtures`] instead. The depth belongs to the ROOT,
/// not to the caller, which is why it is a second function rather than a
/// parameter every live-box call site would have to pass correctly.
pub fn discover_fixtures(canon_root: &Path) -> Result<LoadedCorpus, ReplayError> {
    Ok(load_all(child_dirs(canon_root)?, NameForm::RequestId))
}

/// Walk the DRIVER corpus root, whose fixtures land two levels deep at
/// `<root>/<lane>/<case_id>__<driver>__<config_variant>`. Only the case
/// directories are offered to the loader; a lane directory is never itself
/// a fixture.
///
/// A lane directory holding no case directory contributes nothing --
/// there is no fixture there to load and no fixture there to skip, and
/// counting the lane itself as either would report a walk of the corpus
/// shape as a walk of its contents. That is exactly the fault this
/// function replaced: the single-level walk handed each lane directory
/// to `load_fixture`, which refused it for a missing `meta.json`, so a
/// perfectly good corpus read as `loaded 0, skipped 1`.
pub fn discover_driver_fixtures(driver_root: &Path) -> Result<LoadedCorpus, ReplayError> {
    let mut cases: Vec<PathBuf> = Vec::new();
    for lane in child_dirs(driver_root)? {
        cases.extend(child_dirs(&lane)?);
    }
    Ok(load_all(cases, NameForm::DriverLeaf))
}

fn read_meta(dir: &Path) -> Result<FixtureMeta, ReplayError> {
    let path = dir.join(META_JSON);
    let bytes = read_file_or_missing(&path)?;
    let meta: FixtureMeta = serde_json::from_slice(&bytes).map_err(|e| ReplayError::Json {
        path: path.display().to_string(),
        source: e,
    })?;
    // `!=`, not `>`: clause 2 of the rule on FIXTURE_SCHEMA_VERSION. A
    // lower major is a directory shape this loader cannot read either.
    if meta.schema_version != FIXTURE_SCHEMA_VERSION {
        return Err(ReplayError::UnsupportedSchemaVersion {
            path: path.display().to_string(),
            found: meta.schema_version,
            supported: FIXTURE_SCHEMA_VERSION,
        });
    }
    Ok(meta)
}

fn read_required_json(dir: &Path, name: &str) -> Result<Value, ReplayError> {
    let path = dir.join(name);
    let bytes = read_file_or_missing(&path)?;
    serde_json::from_slice(&bytes).map_err(|e| ReplayError::Json {
        path: path.display().to_string(),
        source: e,
    })
}

fn read_required_headers(dir: &Path, name: &str) -> Result<Vec<(String, String)>, ReplayError> {
    let path = dir.join(name);
    let value = read_required_json(dir, name)?;
    parse_headers_value(&value, &path)
}

/// Read body + headers for an optional response slot, taking presence
/// from the directory itself: each of the two files is read when it
/// exists and yields an empty vector when it does not. The four
/// combinations (both, body only, headers only, neither) are all valid
/// -- a stream capture legitimately has response HEADERS with no
/// response BODY, since the body arrives as SSE frames rather than a
/// single logged JSON value.
#[allow(clippy::type_complexity)]
fn read_optional_response(
    dir: &Path,
    body_name: &str,
    headers_name: &str,
) -> Result<(Vec<u8>, Vec<(String, String)>), ReplayError> {
    let body_path = dir.join(body_name);
    let body = if body_path.exists() {
        read_file_or_missing(&body_path)?
    } else {
        Vec::new()
    };
    let headers_path = dir.join(headers_name);
    let headers = if headers_path.exists() {
        let value = read_required_json(dir, headers_name)?;
        parse_headers_value(&value, &headers_path)?
    } else {
        Vec::new()
    };
    Ok((body, headers))
}

/// Read a file's bytes; map `NotFound` to `MissingFile` (which carries
/// the path) and any other io error to `Io { path, source }`. A file
/// ending in routectl's own trace truncation marker is refused here, so
/// every fixture file passes the check exactly once and the refusal
/// names truncation rather than surfacing as a downstream JSON parse
/// error.
fn read_file_or_missing(path: &Path) -> Result<Vec<u8>, ReplayError> {
    let bytes = fs::read(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ReplayError::MissingFile(path.display().to_string())
        } else {
            ReplayError::Io {
                path: path.display().to_string(),
                source: e,
            }
        }
    })?;
    if let Some(marker) = truncation_marker(&bytes) {
        return Err(ReplayError::TruncatedBody {
            path: path.display().to_string(),
            marker,
        });
    }
    Ok(bytes)
}

/// Leading and trailing literals of the marker `truncate_json_for_log`
/// (`routectl-core/src/log_safe.rs`) appends to a clipped body:
/// `... [truncated at <cap> bytes]`.
const TRUNCATION_MARKER_HEAD: &str = "... [truncated at ";
const TRUNCATION_MARKER_TAIL: &str = " bytes]";

/// Widest byte window the marker can occupy: both literals plus a
/// `usize` cap in decimal. The 20 is exactly `usize::MAX`'s decimal
/// width (`18446744073709551615`), so the window is TIGHT -- it has no
/// slack, and any change to either literal must be reflected here or a
/// real marker will fall outside the window and go undetected.
const TRUNCATION_MARKER_WINDOW: usize =
    TRUNCATION_MARKER_HEAD.len() + 20 + TRUNCATION_MARKER_TAIL.len();

/// The exact truncation marker this file ends with, if any.
///
/// ANCHORED TO THE TAIL AND MATCHED IN FULL -- head literal, decimal
/// cap, tail literal -- deliberately, not the bare phrase `truncated
/// at`.
///
/// End-anchoring makes a false positive STRUCTURALLY impossible, not
/// merely unlikely: valid JSON always ends with `}` or `]`, so a
/// well-formed fixture cannot end with the marker, and a body that
/// merely discusses truncation always keeps the phrase inside a string
/// value. Only a clipped body has the marker as its final bytes.
///
/// The empirical case for full-marker over bare-phrase matching, from
/// a 250-fixture private corpus measured on 2026-08-26 that no longer
/// exists (no test asserts these counts): the bare phrase matches 12
/// files, every one of them legitimate prompt content (a captured
/// system-reminder reading "...which was truncated at 27748 chars") and
/// every one of them valid JSON; the full marker matches 0. A
/// bare-phrase detector would therefore refuse healthy fixtures at a
/// 100% false-positive rate.
pub fn truncation_marker(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().rposition(|b| !b.is_ascii_whitespace())? + 1;
    let start = end.saturating_sub(TRUNCATION_MARKER_WINDOW);
    let tail = String::from_utf8_lossy(&bytes[start..end]);
    let rest = tail.strip_suffix(TRUNCATION_MARKER_TAIL)?;
    let digits_len = rest.bytes().rev().take_while(u8::is_ascii_digit).count();
    if digits_len == 0 {
        return None;
    }
    let (head, digits) = rest.split_at(rest.len() - digits_len);
    if !head.ends_with(TRUNCATION_MARKER_HEAD) {
        return None;
    }
    Some(format!(
        "{TRUNCATION_MARKER_HEAD}{digits}{TRUNCATION_MARKER_TAIL}"
    ))
}

/// Decode a header file. Format: a JSON array of two-element
/// `[name, value]` arrays (mirrors `routectl_core::log_safe::headers_to_json`).
fn parse_headers_value(value: &Value, path: &Path) -> Result<Vec<(String, String)>, ReplayError> {
    let arr = value
        .as_array()
        .ok_or_else(|| ReplayError::InvalidHeaderFormat {
            path: path.display().to_string(),
        })?;
    let mut out = Vec::with_capacity(arr.len());
    for pair in arr {
        let pair_arr = pair
            .as_array()
            .ok_or_else(|| ReplayError::InvalidHeaderFormat {
                path: path.display().to_string(),
            })?;
        if pair_arr.len() != 2 {
            return Err(ReplayError::InvalidHeaderFormat {
                path: path.display().to_string(),
            });
        }
        let name = pair_arr[0]
            .as_str()
            .ok_or_else(|| ReplayError::InvalidHeaderFormat {
                path: path.display().to_string(),
            })?;
        let val = pair_arr[1]
            .as_str()
            .ok_or_else(|| ReplayError::InvalidHeaderFormat {
                path: path.display().to_string(),
            })?;
        out.push((name.to_string(), val.to_string()));
    }
    Ok(out)
}
