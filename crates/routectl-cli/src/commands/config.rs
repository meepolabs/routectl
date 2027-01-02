//! `routectl config <subcommand>` -- check, show, example.

use routectl_auth::oauth::is_known_provider;
use routectl_auth::{OAuthStore, SecretRef, SecretScheme, SecretStore};
use routectl_core::{Error, Result, render_operator_name, sanitize_for_log_with_cap};
use routectl_router::{
    Config, collect_config_validation, locate_dotted_path, resolve_model_provider,
};

use crate::commands::config_member_build::{OfflineCheckStore, member_build_errors};
use crate::commands::seat_report::{
    pool_rows, seat_pool_lines, seat_reference_is_stored, stored_seat_pool_rows,
};
use crate::server::{CompositeStore, ListenerTokenFailure, validate_listener_tokens};

/// Validate the loaded config: parse syntax (already done by main.rs), run
/// the shared validator suite and report any aliases that reference unknown
/// providers, then, only when that finds no error, resolve every secret
/// reference (env / file; `oauth://` refs are checked for PRESENCE only, and
/// `literal:` refs are rejected).
///
/// `raw_text` is the config file's original TOML, threaded through so a
/// semantic error whose message names a config key/path can be rendered with
/// the source line it came from. It is `None` when the text was unreadable;
/// every error then falls back to its plain message. Locating a line is a
/// presentation nicety and never turns into a load error.
///
/// The OAuth seat-pool block is purely informational: it never enters
/// [`CheckReport`] and never moves the exit code, so an unreadable credential
/// store still reports `ok` (with the pool counts rendered as unknown).
pub async fn check(config: &Config, raw_text: Option<&str>) -> Result<()> {
    let secrets = CompositeStore::open_default().await?;
    let stored = stored_seat_keys().await;
    let CheckFindings {
        mut errors,
        warnings,
    } = check_findings(config, raw_text, &secrets, &stored).await;

    // Serve and reload build each pool member once validation passes and
    // refuse the config when one cannot be built; check runs the same build,
    // over a store that never refreshes, so it refuses the same configs.
    if errors.is_empty() {
        let offline: std::sync::Arc<dyn SecretStore> =
            std::sync::Arc::new(OfflineCheckStore::open_default().await);
        errors.extend(
            member_build_errors(config, offline)
                .await
                .into_iter()
                .map(|e| locate(raw_text, e)),
        );
    }
    errors.extend(
        listener_token_error(config)
            .await
            .map(|e| locate(raw_text, e)),
    );

    println!("config check:");
    println!("  providers: {}", config.providers.len());
    println!("  aliases:   {}", config.aliases.len());
    println!(
        "  bind:      http://{}:{}",
        config.server.host, config.server.port
    );

    let seat_lines = seat_pool_lines(
        &pool_rows(config, stored.as_deref()),
        &stored_seat_pool_rows(config, stored.as_deref()),
    );
    if !seat_lines.is_empty() {
        println!();
        for line in &seat_lines {
            println!("{line}");
        }
    }

    if !warnings.is_empty() {
        println!("\nwarnings ({}):", warnings.len());
        for w in &warnings {
            println!("  - {}", safe_line(w));
        }
    }

    if !errors.is_empty() {
        println!("\nerrors ({}):", errors.len());
        for e in &errors {
            println!("  - {}", safe_line(e));
        }
        return Err(Error::Config(format!("{} config error(s)", errors.len())));
    }

    println!("\nok.");
    Ok(())
}

/// The error and warning lines of `config check` before member construction.
struct CheckFindings {
    errors: Vec<String>,
    warnings: Vec<String>,
}

/// Collect the ref-parse errors and the shared validator suite (model
/// references, every startup validator, managed-credential containment)
/// first, and resolve secret refs only when both are clean: an entry the
/// suite refuses never has any of its credentials read, the same gate that
/// precedes member construction. Resolution warnings lead the warning list.
async fn check_findings(
    config: &Config,
    raw_text: Option<&str>,
    secrets: &dyn SecretStore,
    stored: &Option<Vec<String>>,
) -> CheckFindings {
    let mut errors = secret_ref_parse_errors(config, raw_text);
    let report = validation_report(config, raw_text);
    errors.extend(report.errors);

    let mut warnings = if errors.is_empty() {
        secret_ref_resolution_warnings(config, secrets, stored).await
    } else {
        Vec::new()
    };
    warnings.extend(report.warnings);
    CheckFindings { errors, warnings }
}

/// The `[server.auth].tokens` entry `serve` would refuse at startup, as one
/// line, through the same per-entry walk and the store's validation-only
/// check. The line names the entry and the ref scheme, never the ref, value,
/// variable or path, and nothing about the entry is logged. `None` when that
/// entry names an unknown login provider: the shared validation reports it.
pub(crate) async fn listener_token_error(config: &Config) -> Option<String> {
    let tokens = config.server.auth.as_ref()?.tokens.as_slice();
    let err = validate_listener_tokens(tokens).await.err()?;
    if let Ok(SecretRef::OAuth { provider, .. }) = SecretRef::parse(&tokens[err.entry - 1])
        && !is_known_provider(&provider)
    {
        return None;
    }
    let reason = match err.failure {
        ListenerTokenFailure::Parse(e) => e.to_string(),
        ListenerTokenFailure::Resolve(_) => format!(
            "cannot resolve secret-ref (scheme `{}`)",
            scheme_of(&tokens[err.entry - 1])
        ),
        ListenerTokenFailure::Empty => {
            return Some(err.to_string());
        }
    };
    Some(format!(
        "[server.auth].tokens entry #{}: {reason}",
        err.entry
    ))
}

/// Longest reported error/warning line, in characters. Every validator
/// formats operator-written TOML keys into its message, and the longest
/// legitimate one (the managed-Anthropic containment error) runs past the
/// shared 256-char log-field budget, which would truncate a benign
/// message. This ceiling bounds the line without reaching any real
/// one.
///
/// Shared with the doctor render of the same validator messages so both
/// report surfaces truncate at one ceiling.
pub(crate) const MAX_REPORTED_LINE_CHARS: usize = 512;

/// One-line rendering of a reported error or warning.
///
/// Every validator interpolates operator-written table keys and values into
/// its message, so this one render point control-char-filters the whole
/// suite's output: a config key bearing a newline plus an ANSI sequence would
/// otherwise span lines and forge a fabricated report entry. Mirrors the
/// filtering the doctor render applies to the same validator messages, and
/// every other printer of these lines (the edit gate, login's skip) uses it.
pub(crate) fn safe_line(message: &str) -> String {
    sanitize_for_log_with_cap(message, MAX_REPORTED_LINE_CHARS)
}

/// Read-only resolution check of every provider's secret refs.
///
/// `oauth://` refs are checked against `stored_seat_keys` for PRESENCE
/// instead of being resolved: `SecretStore::get` refreshes a near-expiry
/// token, which means a network POST to the provider's token endpoint plus a
/// credentials-file write during a command an operator expects to only read.
/// Presence answers the question check actually asks -- is the credential
/// this ref names there -- and cannot mutate anything. Non-oauth refs
/// (`env://` / `file://`) resolve as before: their resolution is a local read
/// with no side effect.
///
/// The three-way taxonomy for an `oauth://` ref:
///   - store readable and a named seat is stored -> silent;
///   - store readable, no seat matches -> unresolved warning;
///   - store unreadable (`stored_seat_keys` is `None`) -> a static
///     cannot-verify warning, since absence is unknowable.
///
/// Every message names the SCHEME only -- never the ref, the seat, or the
/// store path.
async fn secret_ref_resolution_warnings(
    config: &Config,
    secrets: &dyn SecretStore,
    stored_seat_keys: &Option<Vec<String>>,
) -> Vec<String> {
    let mut warnings = Vec::new();
    for (name, entry) in &config.providers {
        for uri in entry.secret_uris() {
            // Parse errors are collected separately by
            // `secret_ref_parse_errors`; here we only check the refs that
            // parse, so an unparseable ref is skipped rather than
            // double-reported.
            let Ok(parsed) = SecretRef::parse(uri) else {
                continue;
            };
            if let SecretRef::OAuth { provider, label } = &parsed {
                if let Some(warning) =
                    oauth_presence_warning(name, provider, label.as_deref(), stored_seat_keys)
                {
                    warnings.push(warning);
                }
                continue;
            }
            // The store's error names the variable or the file path, so the
            // line carries the scheme alone.
            if secrets.get(&parsed).await.is_err() {
                warnings.push(format!(
                    "provider `{}`: cannot resolve secret-ref (scheme `{}`)",
                    render_operator_name(name),
                    scheme_of(uri),
                ));
            }
        }
    }
    warnings
}

/// The presence verdict for one `oauth://` ref, or `None` when the store
/// holds a seat the ref names (the silent, healthy case).
fn oauth_presence_warning(
    entry: &str,
    provider: &str,
    label: Option<&str>,
    stored_seat_keys: &Option<Vec<String>>,
) -> Option<String> {
    let entry = render_operator_name(entry);
    match stored_seat_keys {
        // Unknowable, not absent: claiming "unresolved" here would send the
        // operator to `routectl login` for a credential that may well be
        // stored. The seat-pool block above renders the same distinction.
        None => Some(format!(
            "provider `{entry}`: cannot verify secret-ref (scheme `oauth://`): \
             the credential store could not be opened"
        )),
        Some(keys) if seat_reference_is_stored(provider, label, keys) => None,
        Some(_) => Some(format!(
            "provider `{entry}`: unresolved secret-ref (scheme `oauth://`): \
             no stored credential for the seat it names; run `routectl login` for it"
        )),
    }
}

/// Snapshot of the credential store's seat keys for the informational
/// seat-pool block, or `None` when the store could not be OPENED.
///
/// Opened directly through [`OAuthStore`] rather than through the composite
/// store on purpose: the composite's `list_seats` echoes a pinned ref back as
/// a one-element list when its oauth arm is absent, which would report a
/// confident "1 seat" for exactly the unreadable-store case this block exists
/// to make visible. A merely-missing credentials file opens as an empty store,
/// so "nothing logged in" stays distinguishable from "cannot tell".
async fn stored_seat_keys() -> Option<Vec<String>> {
    let store = OAuthStore::open_default().await.ok()?;
    Some(store.list().await.into_iter().map(|(key, _)| key).collect())
}

/// The rendered semantic findings of `config check`: error and warning lines
/// with source-line prefixes already applied. Secret-ref resolution (which
/// needs the async secret store) stays in [`check`]; everything derivable
/// from the parsed config plus raw text lives here so the line rendering is
/// exercisable without touching the store.
pub struct CheckReport {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

/// Build the [`CheckReport`] for `config`: the model->provider reference
/// check plus the shared startup validator suite, each error prefixed with
/// its source line via `locate` when `raw_text` names one. The validator
/// suite returns bare messages; the `config: ` prefix is re-added so each
/// listed error reads the same as when these validators surfaced through
/// `Error::Config` directly.
///
/// The suite's own warnings are carried through. `check` and `doctor`
/// render the warning half; the gate caller (`edit_pipeline::gate`) reads
/// `errors` alone, so an advisory finding never blocks a write.
pub fn validation_report(config: &Config, raw_text: Option<&str>) -> CheckReport {
    let mut errors: Vec<String> = Vec::new();

    for (nickname, model) in &config.models {
        if resolve_model_provider(config, &model.provider).is_none() {
            errors.push(locate(
                raw_text,
                format!(
                    "model `{}` references unknown provider or pool `{}` (not in \
                     [providers] or [pools])",
                    render_operator_name(nickname),
                    render_operator_name(&model.provider),
                ),
            ));
        }
    }

    let validation = collect_config_validation(config);
    errors.extend(
        validation
            .errors
            .into_iter()
            .map(|e| locate(raw_text, format!("config: {e}"))),
    );

    CheckReport {
        errors,
        warnings: validation.warnings,
    }
}

/// Collect the secret-ref PARSE errors across every provider entry: the
/// store-independent half of [`check`]'s secret-ref pass. Each entry's
/// [`secret_uris`](routectl_router::ProviderEntry::secret_uris) are run through
/// `SecretRef::parse`; an unrecognized scheme is an error. Secret
/// RESOLUTION (which needs the async store and yields warnings, not errors)
/// stays in [`check`]. Kept sync and store-free so the full config-check
/// error path is exercisable in tests without a `SecretStore`.
///
/// The rendered scheme -- never the raw URI -- names the failure so a
/// `literal:hunter2` in the TOML cannot leak into shell history or CI logs
/// via this stdout path.
fn secret_ref_parse_errors(config: &Config, raw_text: Option<&str>) -> Vec<String> {
    let mut errors = Vec::new();
    for (name, entry) in &config.providers {
        for uri in entry.secret_uris() {
            if let Err(e) = SecretRef::parse(uri) {
                errors.push(locate(
                    raw_text,
                    format!(
                        "provider `{}`: secret-ref parse failed (scheme `{}`): {e}",
                        render_operator_name(name),
                        scheme_of(uri),
                    ),
                ));
            }
        }
    }
    errors
}

/// Print the resolved config with secrets redacted.
///
/// The output is deliberately NOT round-trippable, and says so in a leading
/// TOML comment: operators paste this into bug reports, so `base_url` is
/// reduced to its origin (dropping any credential in userinfo, path, or query)
/// and literal key refs become sentinels.
pub fn show(config: &Config) -> Result<()> {
    println!("{}", render_show(config)?);
    Ok(())
}

/// The exact text `show` prints, so the redaction boundary is testable without
/// capturing stdout.
pub(crate) fn render_show(config: &Config) -> Result<String> {
    let body = toml::to_string_pretty(&redacted_config(config))
        .map_err(|e| Error::Internal(format!("serialize: {e}")))?;
    Ok(format!(
        "# Secrets are redacted and each provider base_url is reduced to its origin \
         (scheme://host:port), so this output is NOT round-trippable back into a config \
         file -- see your own config.toml for verbatim values.\n{body}"
    ))
}

/// `config` with every credential-bearing value redacted: the tree `config
/// show` prints. Any surface that prints config values starts from this copy.
pub(crate) fn redacted_config(config: &Config) -> Config {
    let mut redacted = config.clone();
    for entry in redacted.providers.values_mut() {
        entry.redact_secrets();
    }
    for entry in redacted.models.values_mut() {
        entry.redact_secrets();
    }
    if let Some(auth) = redacted.server.auth.as_mut() {
        auth.redact_secrets();
    }
    redacted
}

/// Prefix `message` with `(line N): ` when the config text is available and
/// the message names a config key/path that resolves to a source line.
/// Everything else -- no raw text, an unrecognizable message, or a path that
/// does not resolve -- returns `message` unchanged. Locating a line is a
/// display nicety; it must never mutate the error taxonomy or fail the check.
fn locate(raw_text: Option<&str>, message: String) -> String {
    let line = raw_text.and_then(|raw| {
        derive_dotted_path(&message).and_then(|path| locate_dotted_path(raw, &path))
    });
    match line {
        Some(n) => format!("(line {n}): {message}"),
        None => message,
    }
}

/// Derive the dotted config key/path a semantic error refers to, or `None`
/// when the message names no location this can resolve unambiguously.
///
/// Conservative by design -- only the two clearly-anchored message shapes the
/// validators and check produce are recognized:
///
///   - a leading TOML header, `[a.b.c] ...` -> `a.b.c` (the `[retry]`,
///     `[aliases.X]`, `[models.X]`, and
///     `[retry.classes] feature-unsupported` validator errors);
///   - a leading ``alias `X` ``/``model `X` ``/``provider `X` `` clause ->
///     `aliases.X` / `models.X` / `providers.X` (the alias-chain, model->
///     provider-reference, and secret-ref checks).
///
/// A leading `config: ` wrapper (added for validator errors) is stripped
/// first so both wrapped and bare messages derive the same path. Anything
/// else returns `None` and the caller keeps the plain message.
fn derive_dotted_path(message: &str) -> Option<String> {
    let message = message.strip_prefix("config: ").unwrap_or(message);

    if let Some(rest) = message.strip_prefix('[') {
        let header = rest.split(']').next().filter(|h| !h.is_empty())?;
        return Some(header.to_string());
    }

    for (prefix, table) in [
        ("alias `", "aliases"),
        ("model `", "models"),
        ("provider `", "providers"),
    ] {
        if let Some(rest) = message.strip_prefix(prefix) {
            let name = rest.split('`').next().filter(|n| !n.is_empty())?;
            return Some(format!("{table}.{name}"));
        }
    }

    None
}

/// The committed example config, embedded once for every consumer: `config
/// example` prints it and `init --scaffold` writes it. A second
/// `include_str!` of the same file elsewhere would be a copy that no
/// compiler check keeps in step with this one, so callers name this
/// constant instead.
pub(crate) const EXAMPLE_CONFIG: &str = include_str!("../../../../examples/config.toml");

/// Print the example config to stdout.
pub fn example() -> Result<()> {
    print!("{EXAMPLE_CONFIG}");
    Ok(())
}

/// Render the scheme prefix of a SecretRef URI without revealing
/// the underlying name or value. Used in `check`'s user-facing
/// error/warning lines so a `literal:hunter2` in a TOML doesn't
/// leak into shell history or CI logs via stdout.
fn scheme_of(uri: &str) -> &'static str {
    SecretScheme::classify(uri).map_or("unknown", SecretScheme::as_prefix)
}

#[cfg(test)]
#[path = "config_check_lines_tests.rs"]
mod config_check_lines_tests;

#[cfg(test)]
#[path = "config_name_render_tests.rs"]
mod config_name_render_tests;

#[cfg(test)]
mod emitted_example_tests {
    use super::*;

    /// Whatever `config example` emits, THIS build must be able to load --
    /// `config example | routectl config check` is the documented
    /// copy-to-config-dir flow, and an emitted provider kind the running
    /// binary cannot deserialize breaks it at the first step. The assertion
    /// carries no feature gate on purpose: it must hold on every feature
    /// combination the binary can be built with, so a future kind added to
    /// the example behind a cfg gate fails here instead of in an operator's
    /// terminal.
    ///
    /// Scope, stated precisely: this runs TYPED DESERIALIZATION plus the
    /// shared semantic validators (`parse_config` + `validation_report`,
    /// via `gate`). That is exactly what catches the failure this guards --
    /// an `unknown variant` rejection when the example documents a provider
    /// kind the build does not compile.
    ///
    /// It is NOT the full runtime load path: startup additionally runs
    /// `load_effective_config` and then constructs the router and its
    /// providers. So a kind that parses but cannot be BUILT in some feature
    /// build would still pass here (see the repo learning that `config
    /// check` passing does not prove `serve` can build the config). Widening
    /// this to router construction is deliberately not done: it would pull
    /// provider credential resolution into a unit test for no gain against
    /// the parse-shaped defect this pins.
    #[test]
    fn the_emitted_example_config_loads_on_this_build() {
        // Arrange: exactly the bytes `config example` writes to stdout.
        let emitted = EXAMPLE_CONFIG;

        // Act
        let gated = crate::commands::edit_pipeline::gate(emitted);

        // Assert
        let config = gated.unwrap_or_else(|errors| {
            panic!(
                "this build emits an example it cannot load; enabled provider \
                 kinds must cover every kind the example documents: {errors:?}"
            )
        });
        assert!(
            !config.providers.is_empty(),
            "the emitted example must declare providers"
        );
    }

    /// The shipped example must pass `routectl config check` with ZERO
    /// errors on a clean machine -- an operator's first command after
    /// copying it in is that check, and a bundled example the repo's own
    /// validator rejects teaches the wrong shape before it teaches
    /// anything else.
    ///
    /// Both error-producing halves of the check are asserted, because they
    /// fail independently: [`secret_ref_parse_errors`] rejects a ref whose
    /// SCHEME does not parse (a `file://<local-path>` placeholder, a
    /// `literal:` inline key), and [`validation_report`] owns the semantic
    /// suite (unknown model targets, pool coherence, namespace collisions).
    ///
    /// Hermetic by construction: both are sync and store-free, so this
    /// reads no env var, opens no credential store, and touches no HOME.
    /// That is also the boundary of what it proves -- an `env://VAR` that
    /// is unset and an `oauth://` seat with nothing logged in are
    /// WARNINGS, and the example is deliberately shipped in exactly that
    /// state: it passes the check without being boot-ready.
    #[test]
    fn the_shipped_example_config_passes_check_as_shipped() {
        // Arrange
        let text = EXAMPLE_CONFIG;
        let config: Config = toml::from_str(text).expect("the shipped example must parse");

        // Act
        let parse_errors = secret_ref_parse_errors(&config, Some(text));
        let report = validation_report(&config, Some(text));

        // Assert
        assert!(
            parse_errors.is_empty(),
            "every credential ref in examples/config.toml must parse: {parse_errors:?}"
        );
        assert!(
            report.errors.is_empty(),
            "examples/config.toml must pass the shared validator suite: {:?}",
            report.errors
        );
    }
}

#[cfg(test)]
mod mantle_config_check_tests {
    use super::*;

    /// An entry of `format` on the AWS cloud carrier, with the given
    /// credential and auth.
    fn cloud_entry(name: &str, format: &str, credential: &str, auth: &str) -> String {
        format!(
            "[providers.{name}]\n\
             format = \"{format}\"\n\
             cloud = {{ name = \"aws\", region = \"us-west-2\" }}\n\
             credential = \"{credential}\"\n\
             auth = \"{auth}\"\n\n"
        )
    }

    /// The three formats Bedrock's managed surface serves, each on the cloud
    /// carrier with `credential` sent as `auth`.
    fn cloud_lanes(credential: &str, auth: &str) -> String {
        [
            ("anthropic-mantle", "anthropic-messages"),
            ("compat-mantle", "openai-chat"),
            ("responses-mantle", "openai-responses"),
        ]
        .iter()
        .map(|(name, format)| cloud_entry(name, format, credential, auth))
        .collect()
    }

    /// The OpenAI-shape formats on the cloud carrier with a bearer key pass
    /// the full config-check path -- the secret-ref parse walk plus the
    /// shared validator suite -- end-to-end.
    #[test]
    fn openai_mantle_entries_pass_the_full_config_check() {
        let toml_text = cloud_entry(
            "compat-mantle",
            "openai-chat",
            "file:///tmp/whatever",
            "bearer",
        ) + &cloud_entry(
            "responses-mantle",
            "openai-responses",
            "file:///tmp/whatever",
            "bearer",
        );
        let config: Config = toml::from_str(&toml_text).expect("mantle config must parse");

        let parse_errors = secret_ref_parse_errors(&config, Some(&toml_text));
        assert!(
            parse_errors.is_empty(),
            "a cloud bearer credential must pass the parse walk: {parse_errors:?}"
        );

        let report = validation_report(&config, Some(&toml_text));
        assert!(
            report.errors.is_empty(),
            "mantle entries must pass the shared validator suite: {:?}",
            report.errors
        );
    }

    /// All three cloud formats surface their `credential` to the
    /// config-check parse walk: a valid bearer key reference and an AWS
    /// profile each pass both the parse walk and the shared validator suite
    /// end-to-end.
    #[test]
    fn mantle_creds_refs_pass_config_check_on_all_lanes() {
        for (credential, auth) in [
            ("file:///tmp/whatever", "bearer"),
            ("env://AWS_BEARER_TOKEN_BEDROCK", "bearer"),
            ("aws://profile/bedrock-prod", "aws-sigv4"),
        ] {
            let toml_text = cloud_lanes(credential, auth);
            let config: Config = toml::from_str(&toml_text).expect("mantle config must parse");

            let parse_errors = secret_ref_parse_errors(&config, Some(&toml_text));
            assert!(
                parse_errors.is_empty(),
                "`{credential}`: a valid credential must pass the parse walk: {parse_errors:?}"
            );

            let report = validation_report(&config, Some(&toml_text));
            assert!(
                report.errors.is_empty(),
                "`{credential}`: mantle entries must pass the shared validator suite: {:?}",
                report.errors
            );
        }
    }

    /// A malformed credential scheme FAILS config check on every cloud
    /// format -- proof the cloud entry's credential is actually walked. If
    /// it were not surfaced the bogus scheme would slip through to
    /// build/probe instead of the parse walk. A clean cloud entry beside
    /// them raises nothing, so the per-provider hits are not a blanket
    /// failure.
    #[test]
    fn malformed_mantle_creds_ref_scheme_fails_config_check() {
        let toml_text = cloud_lanes("bogus://key", "bearer")
            + &cloud_entry("clean-mantle", "openai-chat", "env://KEY", "bearer");
        let config: Config = toml::from_str(&toml_text).expect("mantle config must parse");

        let parse_errors = secret_ref_parse_errors(&config, Some(&toml_text));
        for provider in ["anthropic-mantle", "compat-mantle", "responses-mantle"] {
            assert!(
                parse_errors.iter().any(|e| e.contains(provider)),
                "malformed credential on `{provider}` must fail the parse walk: {parse_errors:?}"
            );
        }
        assert!(
            !parse_errors.iter().any(|e| e.contains("clean-mantle")),
            "a valid credential beside them must not fail: {parse_errors:?}"
        );
    }

    /// The AWS credential forms name no secret: a profile and the default
    /// chain are not store references, so neither surfaces a spurious parse
    /// error on any cloud format. The malformed-scheme test above is the
    /// control that the walk does reach these entries.
    #[test]
    fn refless_and_empty_mantle_creds_fields_do_not_break_the_walk() {
        for credential in ["aws://profile/bedrock-prod", "aws://chain"] {
            let toml_text = cloud_lanes(credential, "aws-sigv4");
            let config: Config = toml::from_str(&toml_text).expect("mantle config must parse");

            let parse_errors = secret_ref_parse_errors(&config, Some(&toml_text));
            assert!(
                parse_errors.is_empty(),
                "`{credential}` must not surface a parse error: {parse_errors:?}"
            );
        }
    }
}

#[cfg(test)]
mod parse_error_scheme_wording_tests {
    use super::*;

    /// A malformed `oauth://` ref must name its own scheme in the
    /// parse-error line. The line is the only thing an operator sees (the
    /// raw ref is deliberately withheld), so rendering `unknown` for a
    /// scheme the parser knows about points them at nothing.
    #[test]
    fn an_oauth_parse_error_names_the_oauth_scheme() {
        // Arrange
        let toml_text = "[providers.claude]\n\
                         format = \"anthropic-messages\"\n\
                         base_url = \"https://api.anthropic.com\"\n\
                         credential = \"oauth://anthropic#\"\n\
                         auth = \"bearer\"\n";
        let config: Config = toml::from_str(toml_text).expect("config must parse");

        // Act
        let errors = secret_ref_parse_errors(&config, Some(toml_text));

        // Assert
        let error = errors
            .iter()
            .find(|e| e.contains("claude"))
            .unwrap_or_else(|| panic!("expected a parse error for the entry: {errors:?}"));
        assert!(
            error.contains("secret-ref parse failed (scheme `oauth://`)"),
            "{error}"
        );
    }

    /// The control: an existing scheme's wording is unchanged, so the
    /// oauth arm added no shift to the rest of the taxonomy.
    #[test]
    fn an_env_parse_error_still_names_the_env_scheme() {
        // Arrange
        let toml_text = "[providers.compat]\n\
                         format = \"openai-chat\"\n\
                         base_url = \"https://example.invalid/v1\"\n\
                         credential = \"env://\"\n\
                         auth = \"bearer\"\n";
        let config: Config = toml::from_str(toml_text).expect("config must parse");

        // Act
        let errors = secret_ref_parse_errors(&config, Some(toml_text));

        // Assert
        let error = errors
            .iter()
            .find(|e| e.contains("compat"))
            .unwrap_or_else(|| panic!("expected a parse error for the entry: {errors:?}"));
        assert!(
            error.contains("secret-ref parse failed (scheme `env://`)"),
            "{error}"
        );
    }

    /// A relative `file://` ref is refused naming the scheme and the
    /// absolute-path rule, and the line carries no byte of the ref body.
    #[test]
    fn a_relative_file_ref_is_refused_without_echoing_it() {
        // Arrange
        let toml_text = "[providers.compat]\n\
                         format = \"openai-chat\"\n\
                         base_url = \"https://example.invalid/v1\"\n\
                         credential = \"file://sk-ant-SENTINEL\"\n\
                         auth = \"bearer\"\n";
        let config: Config = toml::from_str(toml_text).expect("config must parse");

        // Act
        let errors = secret_ref_parse_errors(&config, Some(toml_text));

        // Assert
        let error = errors
            .iter()
            .find(|e| e.contains("compat"))
            .unwrap_or_else(|| panic!("expected a parse error for the entry: {errors:?}"));
        assert!(
            error.contains("secret-ref parse failed (scheme `file://`)"),
            "{error}"
        );
        assert!(error.contains("absolute path"), "{error}");
        assert!(!error.contains("SENTINEL"), "{error}");
    }

    /// A ref with no recognizable scheme still renders `unknown` -- the
    /// fallthrough is what keeps an unprefixed, possibly-secret value out
    /// of the message.
    #[test]
    fn a_schemeless_ref_still_renders_as_unknown() {
        // Arrange
        let toml_text = "[providers.compat]\n\
                         format = \"openai-chat\"\n\
                         base_url = \"https://example.invalid/v1\"\n\
                         credential = \"sk-not-a-ref\"\n\
                         auth = \"bearer\"\n";
        let config: Config = toml::from_str(toml_text).expect("config must parse");

        // Act
        let errors = secret_ref_parse_errors(&config, Some(toml_text));

        // Assert
        let error = errors
            .iter()
            .find(|e| e.contains("compat"))
            .unwrap_or_else(|| panic!("expected a parse error for the entry: {errors:?}"));
        assert!(
            error.contains("secret-ref parse failed (scheme `unknown`)"),
            "{error}"
        );
        assert!(!error.contains("sk-not-a-ref"), "{error}");
    }
}

#[cfg(test)]
mod show_redaction_tests {
    use super::render_show;
    use routectl_router::Config;

    /// `config show` ADVERTISES redaction, and operators paste its output into
    /// bug reports -- so a credential embedded in a `base_url` (accepted config:
    /// only the `[mitm]` validator rejects userinfo) must appear NOWHERE in the
    /// rendered text, in any position.
    #[test]
    fn show_never_renders_a_credential_carried_by_a_base_url() {
        let toml_text = r#"
[providers.relay]
format = "anthropic-messages"
base_url = "https://svc:sk-userinfo-FAKE@internal.example:8443/v1?key=sk-query-FAKE"
credential = "literal:sk-ant-FAKE-KEY"
auth = "x-api-key"
"#;
        let config: Config = toml::from_str(toml_text).expect("config must parse");

        let rendered = render_show(&config).expect("render must succeed");

        for secret in [
            "sk-userinfo-FAKE",
            "sk-query-FAKE",
            "sk-ant-FAKE-KEY",
            "internal.example:8443/v1",
            "svc:",
            "?key=",
        ] {
            assert!(
                !rendered.contains(secret),
                "`{secret}` must not survive redaction; rendered:\n{rendered}"
            );
        }

        assert!(
            rendered.contains("https://internal.example:8443"),
            "the origin must still be shown so the dump stays diagnostic; rendered:\n{rendered}"
        );
        assert!(
            rendered.contains("literal:[REDACTED]"),
            "the literal key ref must be sentinelled; rendered:\n{rendered}"
        );
    }

    /// The leading comment is what tells the operator the dump cannot be pasted
    /// back into a config file, which is the price of the reduction.
    #[test]
    fn show_leads_with_a_not_round_trippable_notice() {
        let config = Config::default();
        let rendered = render_show(&config).expect("render must succeed");
        let first = rendered.lines().next().expect("at least one line");
        assert!(
            first.starts_with('#'),
            "the notice must be a TOML comment; got: {first}"
        );
        assert!(
            first.contains("NOT round-trippable"),
            "the notice must say the dump is not round-trippable; got: {first}"
        );
    }

    /// `config show` prints the config as written: an omitted first-content
    /// timeout stays omitted (its default is applied at dispatch), while an
    /// explicit one is still printed.
    #[test]
    fn show_prints_retry_first_byte_timeout_only_when_written() {
        let rows = [
            ("omitted", "[retry]\nmax_attempts = 2\n", false),
            (
                "explicit",
                "[retry]\nmax_attempts = 2\nstream_first_byte_timeout_ms = 600000\n",
                true,
            ),
        ];
        for (name, toml_text, expect_key) in rows {
            let config: Config = toml::from_str(toml_text).expect("config must parse");

            let rendered = render_show(&config).expect("render must succeed");

            assert_eq!(
                rendered.contains("stream_first_byte_timeout_ms"),
                expect_key,
                "row `{name}`; rendered:\n{rendered}"
            );
        }
    }
}

#[cfg(test)]
mod beta_floor_override_tests {
    use super::validation_report;
    use routectl_router::Config;

    /// The floor-flag advisory reaches `config check` through the shared
    /// suite, and stays a warning: the error half (which alone sets the exit
    /// code) is untouched.
    #[test]
    fn config_check_warns_on_an_unsupported_floor_flag_without_failing() {
        // Arrange
        let toml_text = "[providers.claude]\n\
                         format = \"anthropic-messages\"\n\
                         base_url = \"https://api.anthropic.com\"\n\
                         credential = \"env://ANTHROPIC_KEY\"\n\
                         auth = \"x-api-key\"\n\
                         \n\
                         [capability.overrides.claude]\n\
                         unsupported = [\"beta:structured-outputs-2025-12-15\"]\n";
        let config: Config = toml::from_str(toml_text).expect("config must parse");

        // Act
        let report = validation_report(&config, Some(toml_text));

        // Assert
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let warning = report
            .warnings
            .iter()
            .find(|w| w.contains("structured-outputs-2025-12-15"))
            .unwrap_or_else(|| panic!("no floor-flag warning: {:?}", report.warnings));
        assert!(warning.contains("claude"), "{warning}");
        assert!(warning.contains("output_config.format"), "{warning}");
    }
}

#[cfg(test)]
mod containment_line_tests {
    use super::{MAX_REPORTED_LINE_CHARS, safe_line, validation_report};
    use routectl_router::Config;

    /// The containment error is the longest validator message a routine
    /// misconfiguration produces; the reported line must carry every part of
    /// it, ending on its final clause rather than a truncation cut.
    #[test]
    fn config_check_reports_the_full_containment_error_untruncated() {
        let toml_text = "[providers.gateway]\n\
                         format = \"anthropic-messages\"\n\
                         base_url = \"https://gateway.example/v1\"\n\
                         credential = \"oauth://anthropic\"\n\
                         auth = \"bearer\"\n";
        let config: Config = toml::from_str(toml_text).expect("config must parse");

        let report = validation_report(&config, Some(toml_text));

        let error = report
            .errors
            .iter()
            .find(|e| e.contains("provider `gateway`") && e.contains("managed `oauth://anthropic`"))
            .unwrap_or_else(|| panic!("no containment error: {:?}", report.errors));
        let line = safe_line(error);
        assert_eq!(&line, error, "the reported line must not be altered");
        assert!(
            error.chars().count() + 64 < MAX_REPORTED_LINE_CHARS,
            "headroom under the reporting cap: {} chars",
            error.chars().count()
        );
        for part in [
            "format = \"anthropic-messages\"",
            "auth = \"bearer\"",
            "https://api.anthropic.com",
            "no cloud, no userinfo, no port",
            "static env:// or file:// credential",
            "no override",
            "base_url and credential are withheld",
        ] {
            assert!(line.contains(part), "missing `{part}`: {line}");
        }
        assert!(line.ends_with("are withheld"), "{line}");
    }
}

#[cfg(test)]
mod check_resolution_order_tests {
    use super::{CheckFindings, check_findings};
    use async_trait::async_trait;
    use routectl_auth::{SecretRef, SecretStore};
    use routectl_core::Result;
    use routectl_router::Config;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Counts every resolution; refuses writes.
    #[derive(Default)]
    struct CountingStore {
        gets: AtomicUsize,
    }

    #[async_trait]
    impl SecretStore for CountingStore {
        async fn get(&self, _: &SecretRef) -> Result<String> {
            self.gets.fetch_add(1, Ordering::SeqCst);
            Ok("counted".to_string())
        }
        async fn set(&self, _: &SecretRef, _: &str) -> Result<()> {
            unreachable!("config check never writes")
        }
        async fn delete(&self, _: &SecretRef) -> Result<()> {
            unreachable!("config check never writes")
        }
    }

    /// The Codex host a managed `oauth://codex` login is contained to.
    const CODEX_BASE: &str = "https://chatgpt.com/backend-api/codex";

    /// A Codex login entry on `base_url` whose second slot is a static
    /// `env://` ref, so a resolution attempt on the entry is visible to the
    /// store.
    fn codex_entry(base_url: &str) -> String {
        format!(
            "[providers.seat]\n\
             format = \"openai-responses\"\n\
             base_url = \"{base_url}\"\n\
             credential = \"oauth://codex#seat-b\"\n\
             auth = \"bearer\"\n\
             account_id_ref = \"env://ROUTECTL_CHECK_ACCOUNT_ID\"\n"
        )
    }

    async fn findings(text: &str) -> (CheckFindings, usize) {
        let config: Config = toml::from_str(text).expect("fixture parses");
        let store = CountingStore::default();
        let found = check_findings(&config, Some(text), &store, &None).await;
        (found, store.gets.load(Ordering::SeqCst))
    }

    #[tokio::test]
    async fn a_contained_entry_has_its_static_refs_resolved() {
        let (found, gets) = findings(&codex_entry(CODEX_BASE)).await;

        assert!(found.errors.is_empty(), "{:?}", found.errors);
        assert_eq!(gets, 1, "the env:// account id ref is resolved");
    }

    #[tokio::test]
    async fn an_entry_containment_refuses_has_no_ref_resolved() {
        for base in [
            "https://gateway.example/backend-api/codex",
            "https://chatgpt.com.gateway.example",
            "http://127.0.0.1:18080",
        ] {
            let (found, gets) = findings(&codex_entry(base)).await;

            assert!(
                found
                    .errors
                    .iter()
                    .any(|e| e.contains("provider `seat`") && e.contains("managed `oauth://codex`")),
                "{base}: containment refuses: {:?}",
                found.errors
            );
            assert_eq!(gets, 0, "{base}: no resolution before containment");
        }
    }

    #[tokio::test]
    async fn a_second_slot_naming_another_vendor_blocks_resolution() {
        let text = "[providers.seat]\n\
                    format = \"openai-responses\"\n\
                    base_url = \"https://chatgpt.com/backend-api/codex\"\n\
                    credential = \"env://ROUTECTL_CHECK_JWT\"\n\
                    auth = \"bearer\"\n\
                    account_id_ref = \"oauth://anthropic#seat-b\"\n";

        let (found, gets) = findings(text).await;

        assert!(
            found
                .errors
                .iter()
                .any(|e| e.contains("managed `oauth://anthropic`")),
            "{:?}",
            found.errors
        );
        assert_eq!(gets, 0);
    }
}

#[cfg(test)]
mod check_account_metadata_tests {
    //! `config check` builds a Codex member whose `account_id_ref` is a
    //! managed login by reading that seat's recorded account id from the
    //! credentials file: no refresh, no write, even for a due seat.

    use std::path::Path;
    use std::sync::Arc;

    use routectl_auth::oauth::testing::{ScriptedRefresh, ScriptedRefreshFlow};
    use routectl_auth::oauth::unix_now;
    use routectl_auth::{OAuthStore, SecretRef, SecretStore};
    use routectl_router::Config;

    use crate::commands::config_member_build::{OfflineCheckStore, member_build_errors};

    /// A Codex seat pooled behind model `gpt`, its account id read from
    /// another seat of the same login.
    const CODEX_POOL: &str = "[providers.seat-a]\n\
         format = \"openai-responses\"\n\
         base_url = \"https://chatgpt.com/backend-api/codex\"\n\
         credential = \"oauth://codex#seat-a\"\n\
         auth = \"bearer\"\n\
         account_id_ref = \"oauth://codex#seat-b\"\n\
         [pools.beta]\n\
         members = [\"seat-a\"]\n\
         [models.gpt]\n\
         provider = \"beta\"\n\
         upstream = \"gpt-5-codex\"\n";

    fn seat(token: &str, expires_at_unix: u64, account_id: Option<&str>) -> serde_json::Value {
        serde_json::json!({
            "access_token": token,
            "refresh_token": "rtok-synthetic",
            "token_type": "Bearer",
            "expires_at_unix": expires_at_unix,
            "scopes": [],
            "account": { "email": null, "account_id": account_id },
            "obtained_at_unix": 0
        })
    }

    fn write_credentials(file: &Path, seats: &[(&str, serde_json::Value)]) {
        let providers: serde_json::Map<String, serde_json::Value> = seats
            .iter()
            .map(|(key, rec)| ((*key).to_string(), rec.clone()))
            .collect();
        let doc = serde_json::json!({ "schema_version": 1, "providers": providers });
        std::fs::write(file, serde_json::to_vec(&doc).expect("json")).expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        }
    }

    /// A scripted store over `seats`; any refresh POST is counted by the flow.
    async fn scripted(
        file: &Path,
        seats: &[(&str, serde_json::Value)],
    ) -> (Arc<ScriptedRefreshFlow>, OAuthStore) {
        write_credentials(file, seats);
        let flow = Arc::new(ScriptedRefreshFlow::new(ScriptedRefresh::Mint(
            "tok-canary-synthetic-minted".into(),
        )));
        let oauth = OAuthStore::open_with_scripted_refresh_for_tests(file, Arc::clone(&flow))
            .await
            .expect("open the scripted store");
        (flow, oauth)
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
    }

    /// Building the member builds a provider, which reads its cookie jar
    /// path from the environment, so the body runs in a child process whose
    /// environment is built at spawn.
    #[test]
    fn check_reads_an_oauth_account_ref_from_the_store_without_refreshing() {
        crate::test_child::in_child(
            module_path!(),
            "check_reads_an_oauth_account_ref_from_the_store_without_refreshing",
            &[],
            |_| {
                let dir = tempfile::tempdir().expect("tempdir");
                runtime().block_on(async {
                    // Arrange: both seats are due for refresh; only seat-b records
                    // an account id. A second store over the same records, without
                    // seat-b's account id, is the control that the slot is read.
                    let due = unix_now() - 60;
                    let config: Config = toml::from_str(CODEX_POOL).expect("fixture parses");
                    let file = dir.path().join("credentials.json");
                    let (flow, oauth) = scripted(
                        &file,
                        &[
                            ("codex#seat-a", seat("tok-canary-synthetic-a", due, None)),
                            (
                                "codex#seat-b",
                                seat(
                                    "tok-canary-synthetic-b",
                                    due,
                                    Some("acct-canary-synthetic-b"),
                                ),
                            ),
                        ],
                    )
                    .await;
                    let before = std::fs::read(&file).expect("read credentials");
                    let control_file = dir.path().join("control-credentials.json");
                    let (control_flow, control_oauth) = scripted(
                        &control_file,
                        &[
                            ("codex#seat-a", seat("tok-canary-synthetic-a", due, None)),
                            ("codex#seat-b", seat("tok-canary-synthetic-b", due, None)),
                        ],
                    )
                    .await;

                    // Act
                    let refusals = member_build_errors(
                        &config,
                        Arc::new(OfflineCheckStore::over(Some(oauth))),
                    )
                    .await;
                    let control = member_build_errors(
                        &config,
                        Arc::new(OfflineCheckStore::over(Some(control_oauth.clone()))),
                    )
                    .await;
                    let live_probe = control_oauth
                        .probe_credential(&SecretRef::parse("oauth://codex#seat-a").expect("ref"))
                        .await;

                    // Assert
                    assert!(refusals.is_empty(), "the member builds from the stored id");
                    assert_eq!(flow.post_count(), 0, "config check must not refresh");
                    let after = std::fs::read(&file).expect("read credentials");
                    assert!(before == after, "config check must not write credentials");
                    assert_eq!(
                        control.len(),
                        1,
                        "control: no recorded id refuses the member"
                    );
                    assert_eq!(live_probe, Ok(()));
                    assert_eq!(
                        control_flow.post_count(),
                        1,
                        "control: the live probe refreshes a due seat"
                    );
                });
            },
        );
    }
}
