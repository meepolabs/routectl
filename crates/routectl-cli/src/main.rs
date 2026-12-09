//! routectl CLI.
//!
//! Subcommands:
//!   serve    Start the local OpenAI-compatible HTTP server.
//!   login    Run the OAuth 2.0 PKCE flow against a managed provider;
//!            tokens persist to ~/.config/routectl/credentials.json.
//!   logout   Remove a provider's tokens from the routectl credentials
//!            store.
//!   refresh  Force a token refresh through the per-provider
//!            single-flight gate, regardless of expiry.
//!   whoami   Print the OAuth provider state from the routectl
//!            credentials store.
//!   test     One-shot completion against an alias or model nickname.
//!   config   Validate or print the resolved config.
//!   prices   Refresh the usage-cost price table.
//!   rc       Print MITM-proxy env vars, or force a CA rotation.

use std::path::PathBuf;
use std::sync::Arc;

use routectl_cli::{commands, server};

use clap::builder::{PossibleValuesParser, TypedValueParser};
use clap::{Parser, Subcommand};
use routectl_usage::GroupDim;

/// Build a clap value-parser that accepts exactly the OAuth provider ids
/// the auth registry knows about. Driven by
/// `routectl_auth::oauth::known_provider_ids()` so `login` / `logout` /
/// `refresh` stay in lockstep with the registry: a new provider added in
/// routectl-auth is accepted here with zero edits, and an unknown value is
/// rejected by clap with the valid set listed in the error.
fn provider_value_parser() -> PossibleValuesParser {
    PossibleValuesParser::new(routectl_auth::oauth::known_provider_ids())
}

/// A clap value-parser for `routectl usage --by` that accepts exactly the
/// tokens of the shared grouping list, so a grouping added there is offered
/// here with zero edits.
fn group_by_value_parser() -> impl TypedValueParser<Value = GroupDim> {
    PossibleValuesParser::new(GroupDim::ALL.map(GroupDim::as_str))
        .try_map(|token| GroupDim::parse(&token).ok_or("not a usage grouping"))
}

#[derive(Debug, Parser)]
#[command(
    name = "routectl",
    version,
    about = "Local LLM gateway: any AI tool, any model you pay for"
)]
struct Cli {
    /// Path to config file. Defaults to `$XDG_CONFIG_HOME/routectl/config.toml`
    /// or `~/.config/routectl/config.toml`.
    #[arg(long, env = "ROUTECTL_CONFIG", global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Start the local HTTP server.
    Serve {
        /// Host bind. Defaults to 127.0.0.1 (loopback only).
        #[arg(long)]
        host: Option<String>,
        #[arg(long)]
        port: Option<u16>,
        /// Override `[mitm] listen_port` for this run; the config file
        /// is not touched. Requires a `[mitm]` block in the config.
        /// Port 0 is rejected: it would bind an OS-selected port with
        /// no readback, so the caller could never learn the real port.
        ///
        /// `rc env` prints `HTTPS_PROXY` from the config file's
        /// `listen_port`, so while this override is in effect its output
        /// disagrees with the port the listener actually bound.
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
        mitm_port: Option<u16>,
        /// Allow non-loopback bind. Refuses without this flag.
        #[arg(long)]
        unsafe_public: bool,
    },
    /// Sign in to a provider account in the browser and store the login.
    ///
    /// Opens the provider's sign-in page in your browser, waits for the
    /// sign-in on a local callback port, and stores the login in the
    /// routectl config folder. Then offers the `config.toml` change that
    /// routes requests to the new account. If you decline it, or there is
    /// no config file to edit, the login is still stored and the command
    /// exits 0. A run without a terminal declines the offer unless you pass
    /// `--yes`. The `antigravity` (Gemini) and `xai` (Grok) logins are under
    /// development, not ready to use.
    Login {
        /// Which provider to log into.
        #[arg(value_parser = provider_value_parser())]
        provider: String,
        /// Print the auth URL to stdout and read the redirect from
        /// stdin instead of launching a browser. For SSH/headless.
        #[arg(long)]
        print_url: bool,
        /// Override the local callback port. Default: random ephemeral.
        #[arg(long)]
        callback_port: Option<u16>,
        /// Seat label. Omit to write the default seat (today's
        /// behavior); pass a name to register an additional same-provider
        /// seat (`oauth://<provider>#<label>`) without overwriting the
        /// default.
        #[arg(long)]
        label: Option<String>,
        /// Apply the offered config change without the confirmation
        /// prompt. The change is still printed before it is written.
        #[arg(long)]
        yes: bool,
    },
    /// Remove a provider's tokens from the routectl credentials store.
    /// First-time logout (no record present) is reported but is not an
    /// error.
    Logout {
        /// Which provider to log out of.
        #[arg(value_parser = provider_value_parser())]
        provider: String,
        /// Seat label. Omit to remove the default seat (today's
        /// behavior); pass a name to remove only that one seat.
        #[arg(long)]
        label: Option<String>,
    },
    /// Force a token refresh for a provider through the per-provider
    /// single-flight gate, regardless of expiry. Useful when a token
    /// has been revoked server-side or before a long-running session.
    Refresh {
        /// Which provider to refresh.
        #[arg(value_parser = provider_value_parser())]
        provider: String,
        /// Seat label. Omit to refresh the default seat (today's
        /// behavior); pass a name to refresh only that one seat.
        #[arg(long)]
        label: Option<String>,
    },
    /// Print the OAuth provider state from the routectl credentials
    /// store. Exits 0 when at least one provider is logged in,
    /// non-zero otherwise.
    Whoami,
    /// Check the config, the stored logins and each provider, and report
    /// what needs fixing.
    ///
    /// Changes nothing. Reports which providers are usable, the config
    /// schema version and the state of each stored login. It also checks
    /// whether each configured provider can be reached. That check is free:
    /// it sends no model request, and a provider you signed in to with
    /// `routectl login` is checked from its stored login only. Doctor also
    /// asks the running routectl server for its needs-attention list and
    /// shows it with the report. With no server running, the report says
    /// the list is unavailable. The list never changes the exit code.
    /// Exits 0 when no check fails, non-zero otherwise.
    Doctor {
        /// Emit the report as JSON (`{schema_version, findings, panels}`)
        /// instead of the human battery. The schema is UNSTABLE.
        #[arg(long)]
        json: bool,
    },
    /// One-shot completion against an alias key or model nickname.
    Test {
        /// Alias key (`[aliases]` entry) or model nickname (`[models.X]` table key).
        target: String,
        /// User prompt. Defaults to a small smoke prompt.
        #[arg(short, long, default_value = "Say hi in exactly five words.")]
        prompt: String,
    },
    /// Validate or print the resolved config.
    Config {
        #[command(subcommand)]
        action: ConfigCmd,
    },
    /// Guided first-run setup: detect stored oauth logins and resolvable
    /// credential env vars, wire the chosen providers plus a single default
    /// route, and write `config.toml` through the same atomic, re-validated
    /// write path the other config commands use. Composes `provider add`
    /// once per selected provider under ONE confirmation, then the single
    /// models/aliases write. Ends at config-written -- it prints the next
    /// steps (run doctor, start serve, a sample curl) but embeds no probe,
    /// installs no service, and launches nothing.
    Init {
        /// Drop the committed starter `config.toml` (expert fast-path)
        /// instead of walking the guided wizard. Fresh path only; refuses
        /// an existing config. Mutually exclusive with the wizard flags.
        #[arg(long, conflicts_with_all = ["default_model", "forwarded"])]
        scaffold: bool,
        /// Non-interactive: select every detected credential and take the
        /// remaining answers from the flags/env. A required value with no
        /// TTY errors actionably instead of prompting.
        #[arg(long)]
        yes: bool,
        /// Upstream model id wired for every selected provider -- the
        /// non-interactive answer to the per-provider model-id prompt.
        #[arg(long = "default-model")]
        default_model: Option<String>,
        /// Include the zero-config forwarded (claude.ai relay) provider and
        /// its alias, captured with no secret prompt.
        #[arg(long)]
        forwarded: bool,
    },
    /// Add or overwrite a provider entry in `config.toml`, routed through
    /// the same atomic, re-validated write path as `config set`. The secret
    /// is supplied by reference (`--secret-ref`) or environment variable
    /// (`--api-key-env`) -- never a bare value on argv. A new or overwritten
    /// provider block is egress-defining and prompts for confirmation unless
    /// `--yes` is given; a non-interactive run without `--yes` declines.
    Provider {
        #[command(subcommand)]
        action: ProviderCmd,
    },
    /// Offline report of a request fixture's token footprint and what
    /// routectl's cache / reduction machinery would do to it. Never
    /// dispatches upstream and never resolves secrets or touches the network.
    PromptSize {
        /// Alias key (`[aliases]` entry) or model nickname (`[models.X]`
        /// table key) whose target provider's cache capability is consulted.
        #[arg(long)]
        alias: String,
        /// Path to a request body fixture (JSON) parsed as a canonical
        /// ChatRequest (OpenAI Chat Completions or Anthropic Messages shape).
        #[arg(long)]
        request: PathBuf,
        /// OPTIONAL cache-break economics projection: the size (in tokens)
        /// of a proposed cache-prefix cut. Supplying this flag turns ON the
        /// projection section; omitting it leaves the report unchanged.
        /// Mutually exclusive with `--steady-state`.
        #[arg(long = "hypothetical-d", conflicts_with = "steady_state")]
        hypothetical_d: Option<u64>,
        /// OPTIONAL: compute and price the REAL deterministic steady-state
        /// trim candidate for the request (front-anchored old-tool-content
        /// elision) instead of a hypothetical cut. Turns ON the projection
        /// section. Mutually exclusive with `--hypothetical-d`.
        #[arg(long = "steady-state")]
        steady_state: bool,
        /// OPTIONAL assumed future-reuse count. When given, also print a
        /// keep/break VERDICT for the cut. When omitted, only the break-even
        /// K* threshold is printed.
        #[arg(long = "hypothetical-k")]
        hypothetical_k: Option<f64>,
        /// OPTIONAL tokens at/after the edit point that must re-write.
        /// Defaults to C (the oldest-first conservative case).
        #[arg(long = "c-after")]
        c_after: Option<u64>,
    },
    /// Summarize recorded usage from the local usage DB (read-only).
    ///
    /// With no window flag and no `--since`, prints a multi-window
    /// summary (today / this week / this month / all time). Calendar
    /// windows use LOCAL time; the week starts Monday. The trailing
    /// windows are exact durations ending now.
    #[command(args_conflicts_with_subcommands = true)]
    Usage {
        #[command(subcommand)]
        action: Option<UsageCmd>,
        #[command(flatten)]
        window: commands::usage::UsageWindowArgs,
        /// Ad-hoc range start (YYYY-MM-DD, local). Conflicts with the
        /// window flags.
        #[arg(long, conflicts_with = "window")]
        since: Option<String>,
        /// Ad-hoc range end (YYYY-MM-DD, local). Defaults to now.
        /// Only valid with `--since`.
        #[arg(long, requires = "since")]
        until: Option<String>,
        /// Break the report down by this dimension. Absent groups by model;
        /// every report ends with a total row.
        #[arg(long, value_parser = group_by_value_parser())]
        by: Option<GroupDim>,
        /// Show extra columns (cost, ctx_peak and ctx_avg, cache_wr: the
        /// cache-write total of every lifetime, ttft_p50/ttft_p90/ttft_p99,
        /// tok/s, srv_tools: server-tool counts) plus per-window lines for
        /// TTFT and end-to-end latency p50/p90/p99.
        #[arg(long)]
        detail: bool,
        /// Override the usage DB path. Defaults to `[usage] db_path`.
        #[arg(long)]
        db: Option<PathBuf>,
        /// Print the K-estimator calibration diagnostic over all history
        /// and exit. Window, --by, and --detail flags are ignored.
        #[arg(long = "k-calibration")]
        k_calibration: bool,
        /// Print the context meter's anchored opening-accuracy gate over an
        /// explicit window (a window flag or `--since`) and exit. A
        /// numerical result only: it never establishes the backend
        /// provenance of a relayed terminal count.
        #[arg(
            long = "opening-accuracy",
            conflicts_with_all = ["by", "detail", "k_calibration"]
        )]
        opening_accuracy: bool,
    },
    // Takes any arguments so every old spelling, `--help` included, gets
    // the pointer and exit 2 rather than clap's unknown-command error.
    /// Removed: use `routectl prices refresh` and `[models.X.pricing]`.
    #[command(hide = true, disable_help_flag = true)]
    Catalog {
        #[arg(num_args = 0.., trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Usage-cost price tables.
    Prices {
        #[command(subcommand)]
        action: PricesCmd,
    },
    /// Print MITM front-proxy env vars, or force a CA rotation.
    /// Requires a `[mitm]` config block.
    Rc {
        #[command(subcommand)]
        action: RcCmd,
    },
    /// Inspect or purge what the daemon has LEARNED about a target's
    /// capabilities. Requires a running `routectl serve`.
    Capability {
        #[command(subcommand)]
        action: CapabilityCmd,
    },
}

#[derive(Debug, Subcommand)]
enum UsageCmd {
    /// Re-stamp the usage DB at an older schema version so the previous
    /// routectl binary can open it (rollback). OFFLINE: refuses while the
    /// daemon, or anything else, has the DB open -- stop `routectl serve`
    /// first. Only a file whose tables are exactly the additive shape of each
    /// version stepped over is accepted; no column, row or table is changed,
    /// and opening the file with this binary migrates it forward again.
    Downgrade {
        /// The schema version to stamp: 22, or 21 through 16, which step
        /// through every version in between (21 steps through 22, 20 through
        /// 22 and 21, and so on down to 16).
        #[arg(
            long,
            value_parser = clap::value_parser!(i64).range(
                *commands::usage_downgrade::SUPPORTED_TARGETS.start()
                    ..=*commands::usage_downgrade::SUPPORTED_TARGETS.end()
            )
        )]
        to: i64,
        /// Override the usage DB path. Defaults to `[usage] db_path`.
        #[arg(long)]
        db: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum CapabilityCmd {
    /// Ask the running daemon to drop ONE learned capability entry for a
    /// lane, so the next request re-evaluates that capability from scratch.
    ///
    /// Goes through the daemon rather than the usage database: the verdict
    /// lives in the daemon's memory, so an offline edit would leave it
    /// steering routing until the next restart. Exits non-zero when the lane
    /// does not parse or the daemon is unreachable.
    ///
    /// A purge removes one OBSERVATION, not a decision -- live traffic can
    /// teach the same negative again. To make the decision durable, set it
    /// under `[capability.overrides]` in your config.
    Purge {
        /// The learned lane to purge on, exactly as `routectl doctor` prints
        /// it: `<provider>#<upstream>`, the `[providers]` entry and the
        /// upstream model id (e.g. `anthropic#claude-sonnet-4-5`).
        lane: String,
        /// The capability key to purge (e.g. `web_search`).
        capability: String,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCmd {
    /// Validate config syntax + provider references.
    Check,
    /// Print the resolved config (secrets redacted). With `--effective`,
    /// also print the provenance-annotated view: model facts tagged with the
    /// source of each price, retry classes tagged config/baked-default.
    Show {
        /// Append the provenance-annotated effective view (model facts, retry
        /// class policy, resolved tuning, capability cells) after the plain
        /// config dump.
        #[arg(long)]
        effective: bool,
    },
    /// Set a config value by dotted path (e.g. `server.port 8788`),
    /// re-validating the whole file through the shared gate before an
    /// atomic write. The value's scalar type is inferred (bool / int /
    /// float / string). An egress-defining change (a provider `format`,
    /// `base_url`, `cloud`, `credential` or `auth`, a pool's members)
    /// prompts for confirmation unless `--yes` is given; a non-interactive
    /// run without `--yes` declines.
    Set {
        /// Dotted config path to the scalar leaf to set.
        path: String,
        /// The value to assign; its scalar type is inferred.
        value: String,
        /// Skip the confirmation prompt for a high-consequence edit.
        #[arg(long)]
        yes: bool,
    },
    /// Remove a config override by dotted path (e.g. `retry.max_attempts`),
    /// so the value falls back to its inherited or built-in default. Parent
    /// tables the removal empties are pruned. The whole file is re-validated
    /// through the shared gate before an atomic write. Removing an
    /// egress-defining override prompts for confirmation unless `--yes` is
    /// given (a non-interactive run without `--yes` declines); removing a key
    /// that is not set writes nothing.
    Unset {
        /// Dotted config path to the key (or override table) to remove.
        path: String,
        /// Skip the confirmation prompt for a high-consequence edit.
        #[arg(long)]
        yes: bool,
    },
    /// Print the example config to stdout.
    Example,
}

#[derive(Debug, Subcommand)]
#[allow(
    clippy::large_enum_variant,
    reason = "parsed once per process from argv; boxing the flag set saves nothing"
)]
enum ProviderCmd {
    /// Add a provider block to `config.toml` (or overwrite one with
    /// `--overwrite`). The credential is given by reference only.
    Add {
        /// Wire format of a provider reached with a key or an AWS credential:
        /// `anthropic-messages` (base URL defaults to api.anthropic.com; pair
        /// with `--credential-source forwarded` for a no-key forwarded
        /// provider), `openai-chat` or `openai-responses` (both require
        /// `--base-url` or `--region`), `bedrock-invoke` or `bedrock-converse`
        /// (require `--region`), or `gemini` (built-in base URL).
        #[arg(
            long,
            conflicts_with = "login",
            value_parser = PossibleValuesParser::new(commands::provider_add::FORMAT_VALUES)
        )]
        format: Option<String>,
        /// How the credential is sent. Default: `aws-sigv4` for an `aws://`
        /// credential, `x-api-key` for `anthropic-messages` over a base URL,
        /// `x-goog-api-key` for `gemini`, else `bearer` (a forwarded
        /// credential is always `bearer`). Written to the entry.
        #[arg(
            long,
            value_parser = PossibleValuesParser::new(commands::provider_add::AUTH_VALUES)
        )]
        auth: Option<String>,
        /// A routectl-managed login (`anthropic` or `codex`): runs the `login`
        /// flow and writes the vendor's entry with an `oauth://<vendor>`
        /// credential.
        #[arg(
            long,
            value_parser = PossibleValuesParser::new(commands::provider_add::LOGIN_VALUES)
        )]
        login: Option<String>,
        /// Seat label for `--login`: logs in that seat and writes
        /// `credential = "oauth://<vendor>#<label>"`. Omit for the default
        /// seat.
        #[arg(long, requires = "login", conflicts_with = "format")]
        label: Option<String>,
        /// Pool for `--login`: the new entry joins this pool (creating it
        /// with `accepts_new_logins = true` when absent) in the same write.
        #[arg(long, requires = "login", conflicts_with_all = ["format", "region"])]
        pool: Option<String>,
        /// Replaced by `--format` / `--login`; refused when given.
        #[arg(long, hide = true)]
        kind: Option<String>,
        /// Operator-facing provider name; the `[providers.<name>]` key.
        #[arg(long)]
        name: String,
        /// Upstream base URL. Required for `openai-chat` and
        /// `openai-responses` unless `--region` is given; optional for
        /// `anthropic-messages`.
        #[arg(long = "base-url")]
        base_url: Option<String>,
        /// AWS region: writes `cloud = { name = "aws", region = "<r>" }`
        /// instead of a base URL. Required for `bedrock-invoke` and
        /// `bedrock-converse`; with `anthropic-messages`, `openai-chat` or
        /// `openai-responses` it selects Bedrock's managed surface.
        #[arg(long, conflicts_with_all = ["base_url", "login"])]
        region: Option<String>,
        /// Environment variable holding the API key; stored as
        /// `credential = "env://<VAR>"` after verifying it resolves now.
        #[arg(long = "api-key-env", group = "secret_source")]
        api_key_env: Option<String>,
        /// A credential reference written verbatim to `credential`
        /// (`env://VAR`, `file:///abs/key`, `oauth://...`,
        /// `aws://profile/<name>`, `aws://chain`). `literal:` refs are
        /// rejected; use `--api-key-stdin`, the hidden prompt, or `env://`.
        #[arg(long = "secret-ref", group = "secret_source")]
        secret_ref: Option<String>,
        /// Read the API key from stdin (pipe it in), capturing it to the
        /// managed 0600 `file://` store. Errors immediately if stdin is a
        /// TTY -- it never blocks waiting for keyboard input.
        #[arg(long = "api-key-stdin", group = "secret_source")]
        api_key_stdin: bool,
        /// Credential source for an `anthropic-messages` provider: `own`
        /// (default -- routectl's configured key) or `forwarded` (relay the
        /// client's captured claude.ai bearer as `credential = "forwarded"`
        /// with `auth = "bearer"`; captures no key, pins the base URL to
        /// api.anthropic.com).
        #[arg(
            long = "credential-source",
            value_parser = clap::builder::PossibleValuesParser::new(["own", "forwarded"])
        )]
        credential_source: Option<String>,
        /// Overwrite an existing provider of the same name (still prompts
        /// for the egress-defining confirmation unless `--yes`).
        #[arg(long)]
        overwrite: bool,
        /// Skip the high-consequence confirmation prompt.
        #[arg(long)]
        yes: bool,
    },
    /// Probe configured providers for reachability without billing a model
    /// call. Read-only: never refreshes a token or mutates config/creds.
    /// With `<name>` probes one provider; omitted probes every configured
    /// provider. Exits nonzero if any probe fails.
    Probe {
        /// Probe only this provider; omit to probe every configured one.
        name: Option<String>,
        /// Emit the report as JSON (schema UNSTABLE) instead of text.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum PricesCmd {
    /// Download the models.dev price list (or read one from a file),
    /// convert and validate it, and atomically replace `prices.json` in the
    /// config folder. The only network call for prices; nothing runs it
    /// automatically. A source that fails validation leaves the previous
    /// file as it was and exits non-zero.
    Refresh {
        /// An http(s) URL or a file path holding a models.dev `api.json`
        /// document. Defaults to `https://models.dev/api.json`.
        #[arg(long)]
        from: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum RcCmd {
    /// Print `HTTPS_PROXY` and `NODE_EXTRA_CA_CERTS` for the configured
    /// MITM listener. Non-zero exit if `[mitm]` is not configured.
    Env,
    /// Re-mint the MITM CA + leaf certificate pair and print the new CA
    /// path. Non-zero exit if `[mitm]` is not configured.
    RegenCa,
}

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        // Every error that reaches here propagates from a `load_config*`
        // helper or is the config-folder refusal (`ConfigFolderError`, whose
        // text the redactor keeps verbatim) -- the loader inlines the
        // offending config VALUE (a secret mistyped into a non-string
        // field), user-controlled keys, and local paths. Route the Display
        // string through the shared fail-safe redactor, the same one
        // `doctor` and `config edit` use. It preserves a message it does not
        // recognize as config-parse/IO verbatim, so a non-loader error stays
        // actionable and its multi-line rendering survives.
        eprintln!(
            "error: {}",
            commands::parse_error_redaction::redact_config_load_error(&e.to_string())
        );
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    routectl_cli::log_sink::init();

    let cli = Cli::parse();
    if matches!(cli.cmd, Cmd::Catalog { .. }) {
        exit_catalog_removed();
    }
    if cli.config.is_none() && reads_config(&cli.cmd) {
        routectl_cli::config_folder::refuse_stranded_config(
            &resolve_config_path(None)?,
            &routectl_cli::config_folder::legacy_config_dirs_from_env(),
        )?;
    }

    let selected_window = usage_window(&cli.cmd);
    match cli.cmd {
        Cmd::Serve {
            host,
            port,
            mitm_port,
            unsafe_public,
        } => {
            let resolved_config_path = resolve_config_path(cli.config.as_deref())?;
            let mut config = load_config(cli.config.as_deref())?;

            if let Some(h) = host {
                config.server.host = h;
            }
            if let Some(p) = port {
                config.server.port = p;
            }
            apply_mitm_port_override(&mut config, mitm_port)?;

            let host = config.server.host.clone();
            let port = config.server.port;
            let config = Arc::new(config);

            if let Err(e) = server::serve(
                config,
                &host,
                port,
                unsafe_public,
                Some(resolved_config_path),
            )
            .await
            {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        }
        Cmd::Login {
            provider,
            print_url,
            callback_port,
            label,
            yes,
        } => {
            let config_path = resolve_config_path(cli.config.as_deref())?;
            if let Err(e) = commands::login::run(
                &provider,
                print_url,
                callback_port,
                label.as_deref(),
                commands::login::ConfigSurface::Auto {
                    config_path: &config_path,
                    yes,
                },
            )
            .await
            {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        }
        Cmd::Logout { provider, label } => {
            if let Err(e) = commands::logout::run(&provider, label.as_deref()).await {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        }
        Cmd::Refresh { provider, label } => {
            if let Err(e) =
                commands::refresh::run(&provider, label.as_deref(), cli.config.as_deref()).await
            {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        }
        Cmd::Whoami => match commands::whoami::run(cli.config.as_deref()).await {
            Ok(code) => std::process::exit(code),
            Err(e) => {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        },
        Cmd::Doctor { json } => {
            let path = resolve_config_path(cli.config.as_deref())?;
            let legacy_dirs = routectl_cli::config_folder::legacy_config_dirs_from_env();
            std::process::exit(commands::doctor::run(&path, &legacy_dirs, json).await);
        }
        Cmd::Test { target, prompt } => {
            let config = load_config(cli.config.as_deref())?;
            if let Err(e) = commands::test::run(config, &target, &prompt).await {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        }
        Cmd::Config { action } => match action {
            ConfigCmd::Check => {
                // `check` is the showcase validation surface: it runs the
                // full shared validator suite itself and renders EVERY error
                // with a source line. Load WITHOUT the fail-fast validation
                // gate so a parseable-but-semantically-invalid config reaches
                // the renderer intact instead of aborting on the first error.
                let config = load_config_unvalidated(cli.config.as_deref())?;
                // Re-read the raw TOML so `check` can render semantic errors
                // with the source line they came from. A read failure here is
                // not fatal: `check` falls back to the plain message.
                let raw = std::fs::read_to_string(resolve_config_path(cli.config.as_deref())?).ok();
                if let Err(e) = commands::config::check(&config, raw.as_deref()).await {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            }
            ConfigCmd::Show { effective } => {
                let result = if effective {
                    let loaded = server::load_effective_config(&resolve_config_path(
                        cli.config.as_deref(),
                    )?)?;
                    let prices = commands::pricing::default_price_book();
                    commands::config_effective::show_effective(
                        &loaded,
                        prices.current().as_deref(),
                        routectl_router::prices::shipped_table(),
                    )
                } else {
                    commands::config::show(&load_config(cli.config.as_deref())?)
                };
                if let Err(e) = result {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            }
            ConfigCmd::Set { path, value, yes } => {
                let config_path = resolve_config_path(cli.config.as_deref())?;
                if let Err(e) = commands::config_edit::run(
                    &config_path,
                    &path,
                    commands::config_edit::EditKind::Set(value),
                    yes,
                ) {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            }
            ConfigCmd::Unset { path, yes } => {
                let config_path = resolve_config_path(cli.config.as_deref())?;
                if let Err(e) = commands::config_edit::run(
                    &config_path,
                    &path,
                    commands::config_edit::EditKind::Unset,
                    yes,
                ) {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            }
            ConfigCmd::Example => {
                if let Err(e) = commands::config::example() {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            }
        },
        Cmd::Init {
            scaffold,
            yes,
            default_model,
            forwarded,
        } => {
            let config_path = resolve_config_path(cli.config.as_deref())?;
            let args = commands::init::InitArgs {
                scaffold,
                yes,
                default_model,
                forwarded,
            };
            if let Err(e) = commands::init::run(&config_path, args).await {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        }
        Cmd::Provider { action } => match action {
            ProviderCmd::Add {
                format,
                auth,
                login,
                label,
                pool,
                kind,
                name,
                base_url,
                region,
                api_key_env,
                secret_ref,
                api_key_stdin,
                credential_source,
                overwrite,
                yes,
            } => {
                if kind.is_some() {
                    eprintln!("error: {}", commands::provider_add::KIND_REPLACED_MESSAGE);
                    std::process::exit(1);
                }
                let config_path = resolve_config_path(cli.config.as_deref())?;
                let args = commands::provider_add::ProviderAddArgs {
                    format,
                    login,
                    label,
                    pool,
                    auth,
                    name,
                    base_url,
                    region,
                    api_key_env,
                    secret_ref,
                    api_key_stdin,
                    credential_source,
                    overwrite,
                    yes,
                };
                if let Err(e) = commands::provider_add::run(&config_path, args).await {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            }
            ProviderCmd::Probe { name, json } => {
                let config_path = resolve_config_path(cli.config.as_deref())?;
                std::process::exit(commands::probe::run(&config_path, name, json).await);
            }
        },
        Cmd::PromptSize {
            alias,
            request,
            hypothetical_d,
            steady_state,
            hypothetical_k,
            c_after,
        } => {
            let config = load_config(cli.config.as_deref())?;
            let projection = commands::prompt_size::ProjectionArgs {
                hypothetical_d,
                hypothetical_k,
                c_after,
                steady_state,
            };
            if let Err(e) = commands::prompt_size::run(config, &alias, &request, projection) {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        }
        Cmd::Usage {
            action: Some(UsageCmd::Downgrade { to, db }),
            ..
        } => {
            let db_path = match db {
                Some(path) => path,
                None => routectl_cli::derived_path::usage_db_path(
                    None,
                    &load_config_unvalidated(cli.config.as_deref())?,
                )?,
            };
            match commands::usage_downgrade::run(&db_path, to) {
                Ok(message) => println!("{message}"),
                Err(e) => {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::Usage {
            action: None,
            since,
            until,
            by,
            detail,
            db,
            k_calibration,
            opening_accuracy,
            ..
        } => {
            let config = load_config_unvalidated(cli.config.as_deref())?;
            let window = selected_window;
            if opening_accuracy {
                let db_path = match routectl_cli::derived_path::usage_db_path(db, &config) {
                    Ok(path) => path,
                    Err(e) => {
                        eprintln!("error: {e}");
                        std::process::exit(commands::opening_accuracy::ERROR_EXIT_CODE);
                    }
                };
                match commands::opening_accuracy::run(
                    &db_path,
                    window,
                    since.as_deref(),
                    until.as_deref(),
                ) {
                    Ok(verdict) => {
                        let code = verdict.exit_code();
                        if code != 0 {
                            std::process::exit(code);
                        }
                    }
                    Err(e) => {
                        eprintln!("error: {e}");
                        std::process::exit(commands::opening_accuracy::ERROR_EXIT_CODE);
                    }
                }
            } else {
                let args = commands::usage::UsageArgs {
                    window,
                    since,
                    until,
                    by,
                    detail,
                    db,
                    k_calibration,
                };
                if let Err(e) = commands::usage::run(&config, &args) {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            }
        }
        // `run` exits on this variant before resolving any config.
        Cmd::Catalog { .. } => unreachable!("handled before config resolution"),
        Cmd::Prices {
            action: PricesCmd::Refresh { from },
        } => match commands::prices::run(from.as_deref()).await {
            Ok(summary) => println!("{summary}"),
            Err(e) => {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        },
        Cmd::Rc { action } => {
            let config = load_config(cli.config.as_deref())?;
            routectl_cli::derived_path::require_mitm_cert_dir(&config)?;
            let result = match action {
                RcCmd::Env => commands::rc::env(&config),
                RcCmd::RegenCa => commands::rc::regen_ca(&config),
            };
            match result {
                Ok(code) => std::process::exit(code),
                Err(e) => {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::Capability { action } => {
            let config = load_config(cli.config.as_deref())?;
            let code = match action {
                CapabilityCmd::Purge { lane, capability } => {
                    commands::capability_purge::run(&config, &lane, &capability).await
                }
            };
            std::process::exit(code);
        }
    }

    Ok(())
}

/// Cold-start config load via `server::load_effective_config`, which shares
/// its parse, preflight, and validate body with the hot-reload path, so
/// cold start and reload treat a config the same way.
fn load_config(
    explicit: Option<&std::path::Path>,
) -> Result<routectl_router::Config, Box<dyn std::error::Error>> {
    let path = resolve_config_path(explicit)?;
    Ok(server::load_effective_config(&path)?.config)
}

/// What `routectl catalog ...` prints before exiting 2.
const CATALOG_REMOVED_MESSAGE: &str = concat!(
    "error: `routectl catalog` has been removed.
  Refresh the price table with `routectl prices refresh`.
  Set a model's prices in config.toml under `[models.X.pricing]`.
  See ",
    routectl_core::doc_link!("CONFIGURATION.md", "model-prices-modelsxpricing"),
    "."
);

fn exit_catalog_removed() -> ! {
    eprintln!("{CATALOG_REMOVED_MESSAGE}");
    std::process::exit(2);
}

/// Cold-start config load that PARSES but SKIPS the fail-fast
/// semantic validation gate. `config check` uses this: it runs the full
/// shared validator suite itself and renders every error with a source line,
/// so it must receive a parseable-but-semantically-invalid config intact
/// rather than have the load abort on the first semantic error. Parse-level
/// failures still propagate (nothing for `check` to render against).
///
/// `usage` uses it too: it reads history and must render it even when the
/// config carries a semantic error the validators would reject -- a report
/// that refuses to run because some unrelated provider block is invalid
/// tells the operator nothing about their spend.
fn load_config_unvalidated(
    explicit: Option<&std::path::Path>,
) -> Result<routectl_router::Config, Box<dyn std::error::Error>> {
    let path = resolve_config_path(explicit)?;
    Ok(server::load_effective_config_unvalidated(&path)?.config)
}

/// Apply the `serve --mitm-port` override to `config.mitm.listen_port`,
/// mirroring how `--port` overrides `[server] port`: the config FILE is
/// never rewritten, so its committed bytes (and any hash of them) stay
/// intact while the booted value differs. Must run BEFORE the router
/// build so `validate_mitm_config`'s port-collision check sees the
/// booted values.
///
/// Fails closed when the override is given but the config carries no
/// `[mitm]` block: nothing would bind the requested port, and silently
/// ignoring it would let the caller believe a listener exists.
fn apply_mitm_port_override(
    config: &mut routectl_router::Config,
    mitm_port: Option<u16>,
) -> Result<(), Box<dyn std::error::Error>> {
    let Some(port) = mitm_port else {
        return Ok(());
    };
    let Some(mitm) = &mut config.mitm else {
        return Err(
            "--mitm-port was given but the config has no [mitm] block; add a [mitm] block to \
             enable the MITM listener, or drop the flag"
                .into(),
        );
    };
    mitm.listen_port = port;
    Ok(())
}

/// The window selected by `routectl usage`'s window flags; `None` when no
/// flag was given (or `cmd` is another command). clap's `window` group
/// guarantees at most one flag is set.
const fn usage_window(cmd: &Cmd) -> commands::usage::WindowFlag {
    match cmd {
        Cmd::Usage { window, .. } => window.selected(),
        _ => commands::usage::WindowFlag::None,
    }
}

/// Resolve the config path the same way `load_config` does, but
/// without reading or parsing. Used to register the file-watch
/// target in `Cmd::Serve`. With no explicit path and no absolute config
/// folder there is no default to read, so the caller gets
/// [`ConfigFolderError::NoFolder`] rather than a path under the working
/// directory.
///
/// [`ConfigFolderError::NoFolder`]: routectl_cli::config_folder::ConfigFolderError::NoFolder
fn resolve_config_path(
    explicit: Option<&std::path::Path>,
) -> Result<PathBuf, routectl_cli::config_folder::ConfigFolderError> {
    if let Some(p) = explicit {
        return Ok(p.to_path_buf());
    }
    routectl_core::config_dir::config_dir()
        .map(|dir| dir.join("config.toml"))
        .ok_or(routectl_cli::config_folder::ConfigFolderError::NoFolder)
}

/// Whether `cmd` reads or writes the config file, so a config left in an
/// old folder must stop it before it runs. The match names every variant at
/// every level, so a new subcommand does not compile until it is classified
/// here. `doctor` is not one: it reports a stranded folder itself.
const fn reads_config(cmd: &Cmd) -> bool {
    match cmd {
        Cmd::Serve { .. }
        | Cmd::Login { .. }
        | Cmd::Test { .. }
        | Cmd::Init { .. }
        | Cmd::PromptSize { .. } => true,
        Cmd::Logout { .. }
        | Cmd::Refresh { .. }
        | Cmd::Whoami
        | Cmd::Doctor { .. }
        | Cmd::Catalog { .. } => false,
        Cmd::Config { action } => match action {
            ConfigCmd::Check
            | ConfigCmd::Show { .. }
            | ConfigCmd::Set { .. }
            | ConfigCmd::Unset { .. } => true,
            ConfigCmd::Example => false,
        },
        Cmd::Provider { action } => match action {
            ProviderCmd::Add { .. } | ProviderCmd::Probe { .. } => true,
        },
        Cmd::Usage { action, .. } => match action {
            None | Some(UsageCmd::Downgrade { .. }) => true,
        },
        Cmd::Prices { action } => match action {
            PricesCmd::Refresh { .. } => false,
        },
        Cmd::Rc { action } => match action {
            RcCmd::Env | RcCmd::RegenCa => true,
        },
        Cmd::Capability { action } => match action {
            CapabilityCmd::Purge { .. } => true,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_removal_message_links_the_model_prices_section() {
        assert_eq!(
            CATALOG_REMOVED_MESSAGE,
            format!(
                "error: `routectl catalog` has been removed.\n  \
                 Refresh the price table with `routectl prices refresh`.\n  \
                 Set a model's prices in config.toml under `[models.X.pricing]`.\n  \
                 See {}.",
                routectl_core::doc_link!("CONFIGURATION.md", "model-prices-modelsxpricing")
            )
        );
    }

    /// Each row is a command line naming a subcommand that no longer
    /// exists; clap must reject it as an unknown subcommand rather than
    /// route it to a surviving family.
    #[test]
    fn removed_commands_are_rejected() {
        let removed: &[(&str, &[&str])] = &[
            ("pricing alias", &["routectl", "pricing", "list"]),
            (
                "provider capture-envelope",
                &[
                    "routectl",
                    "provider",
                    "capture-envelope",
                    "--provider",
                    "p",
                    "--out",
                    "o",
                ],
            ),
        ];

        for (name, argv) in removed {
            let err = Cli::try_parse_from(*argv)
                .err()
                .unwrap_or_else(|| panic!("{name}: {argv:?} parsed but must be rejected"));
            assert_eq!(
                err.kind(),
                clap::error::ErrorKind::InvalidSubcommand,
                "{name}: {argv:?} rejected with the wrong error kind"
            );
        }
    }

    /// Every old `catalog` spelling, flags and `--help` included, parses
    /// to the hidden pointer command instead of a clap error.
    #[test]
    fn every_old_catalog_spelling_parses_to_the_pointer_command() {
        let rows: &[(&str, &[&str])] = &[
            ("bare", &["routectl", "catalog"]),
            ("list", &["routectl", "catalog", "list"]),
            (
                "import with flag",
                &["routectl", "catalog", "import", "--yes"],
            ),
            ("set with fields", &["routectl", "catalog", "set", "x", "y"]),
            ("help flag", &["routectl", "catalog", "--help"]),
        ];
        for (name, argv) in rows {
            let cli = Cli::try_parse_from(*argv)
                .unwrap_or_else(|e| panic!("{name}: {argv:?} must parse: {e}"));
            assert!(
                matches!(cli.cmd, Cmd::Catalog { .. }),
                "{name}: {argv:?} parsed to {:?}",
                cli.cmd
            );
        }
    }

    #[test]
    fn prices_refresh_parses_with_and_without_a_source() {
        let rows: [(&[&str], Option<&str>); 2] = [
            (&["routectl", "prices", "refresh"], None),
            (
                &["routectl", "prices", "refresh", "--from", "api.json"],
                Some("api.json"),
            ),
        ];
        for (argv, expected) in rows {
            let cli = Cli::parse_from(argv);
            let Cmd::Prices {
                action: PricesCmd::Refresh { from },
            } = cli.cmd
            else {
                panic!("{argv:?} did not parse to prices refresh");
            };
            assert_eq!(from.as_deref(), expected, "{argv:?}");
        }
    }

    /// Positive control for `removed_commands_are_rejected`: the `provider`
    /// family a removed subcommand lived under still parses its survivors.
    #[test]
    fn provider_probe_parses_to_the_provider_family() {
        let cli = Cli::parse_from(["routectl", "provider", "probe"]);
        assert!(matches!(
            cli.cmd,
            Cmd::Provider {
                action: ProviderCmd::Probe {
                    name: None,
                    json: false
                }
            }
        ));
    }

    /// The secret-source arg group is mutually exclusive: `--api-key-env`
    /// and `--secret-ref` together is a clap-layer rejection, so a bare
    /// value never has two competing sources to resolve.
    #[test]
    fn provider_add_rejects_two_secret_sources() {
        let result = Cli::try_parse_from([
            "routectl",
            "provider",
            "add",
            "--format",
            "openai-chat",
            "--name",
            "x",
            "--base-url",
            "http://127.0.0.1:1",
            "--api-key-env",
            "SOME_VAR",
            "--secret-ref",
            "file:///abs/key",
        ]);
        assert!(
            result.is_err(),
            "clap must reject two secret sources at once"
        );
    }

    /// `--api-key-stdin` joins the same mutually-exclusive group, so it
    /// cannot be combined with `--api-key-env` (or `--secret-ref`).
    #[test]
    fn provider_add_rejects_stdin_plus_env() {
        let result = Cli::try_parse_from([
            "routectl",
            "provider",
            "add",
            "--format",
            "openai-chat",
            "--name",
            "x",
            "--base-url",
            "http://127.0.0.1:1",
            "--api-key-stdin",
            "--api-key-env",
            "SOME_VAR",
        ]);
        assert!(
            result.is_err(),
            "clap must reject --api-key-stdin together with --api-key-env"
        );
    }

    /// `--credential-source` only accepts the two known values.
    #[test]
    fn provider_add_rejects_unknown_credential_source() {
        let result = Cli::try_parse_from([
            "routectl",
            "provider",
            "add",
            "--format",
            "anthropic-messages",
            "--name",
            "x",
            "--credential-source",
            "bogus",
        ]);
        assert!(
            result.is_err(),
            "clap must reject an unknown --credential-source value"
        );
    }

    /// `--format`, `--auth` and `--login` take only the values `provider add`
    /// builds; `--format` with `--login`, and `--label` or `--pool` without
    /// `--login`, are clap-layer rejections.
    #[test]
    fn provider_add_target_flags_parse_only_supported_values() {
        let base = ["routectl", "provider", "add", "--name", "x"];
        let parses = |extra: &[&str]| {
            let argv: Vec<&str> = base.iter().chain(extra).copied().collect();
            Cli::try_parse_from(argv).is_ok()
        };
        let rows: &[(&[&str], bool)] = &[
            (&["--format", "openai-responses"], true),
            (&["--format", "gemini", "--auth", "x-goog-api-key"], true),
            (&["--login", "codex"], true),
            (&["--login", "codex", "--label", "work"], true),
            (&["--login", "codex", "--pool", "codex"], true),
            (&["--pool", "codex"], false),
            (&["--format", "gemini", "--pool", "codex"], false),
            (&["--pool", "codex", "--format", "gemini"], false),
            (
                &[
                    "--login",
                    "codex",
                    "--pool",
                    "codex",
                    "--region",
                    "us-east-1",
                ],
                false,
            ),
            (&["--pool", "codex", "--region", "us-east-1"], false),
            (&["--format", "gemini", "--label", "work"], false),
            (&["--label", "work"], false),
            (
                &["--format", "bedrock-invoke", "--region", "us-east-1"],
                true,
            ),
            (
                &["--format", "bedrock-converse", "--auth", "aws-sigv4"],
                true,
            ),
            (&["--format", "gemini-cloud-code"], false),
            (&["--format", "openai-chat", "--auth", "sigv4"], false),
            (
                &[
                    "--format",
                    "openai-chat",
                    "--region",
                    "us-east-1",
                    "--base-url",
                    "https://x.example",
                ],
                false,
            ),
            (&["--login", "codex", "--region", "us-east-1"], false),
            (&["--region", "us-east-1", "--login", "codex"], false),
            (&["--login", "xai"], false),
            (
                &["--format", "anthropic-messages", "--login", "anthropic"],
                false,
            ),
        ];
        for (extra, expected) in rows {
            assert_eq!(parses(extra), *expected, "{extra:?}");
        }
    }

    /// A single secret source parses cleanly to the `provider add` variant.
    #[test]
    fn provider_add_accepts_one_secret_source() {
        let cli = Cli::parse_from([
            "routectl",
            "provider",
            "add",
            "--format",
            "anthropic-messages",
            "--name",
            "claude",
            "--secret-ref",
            "env://ANTHROPIC_API_KEY",
        ]);
        assert!(matches!(
            cli.cmd,
            Cmd::Provider {
                action: ProviderCmd::Add { .. }
            }
        ));
    }

    /// `init` parses the full flag surface and reaches the `Cmd::Init` variant.
    #[test]
    fn init_parses_the_scaffold_and_wizard_flags() {
        let cli = Cli::parse_from(["routectl", "init", "--scaffold"]);
        assert!(matches!(cli.cmd, Cmd::Init { scaffold: true, .. }));

        let cli = Cli::parse_from([
            "routectl",
            "init",
            "--yes",
            "--default-model",
            "gpt-4o",
            "--forwarded",
        ]);
        assert!(matches!(
            cli.cmd,
            Cmd::Init {
                scaffold: false,
                yes: true,
                forwarded: true,
                default_model: Some(_),
                ..
            }
        ));
    }

    /// `prompt-size` prices from per-provider-kind cache rules, which have a
    /// single TTL, so the TTL-tier flag is gone: clap rejects it as an
    /// unknown argument while the same command line without it parses.
    #[test]
    fn prompt_size_rejects_the_removed_ttl_tier_flag() {
        let base: &[&str] = &[
            "routectl",
            "prompt-size",
            "--alias",
            "heavy",
            "--request",
            "fixture.json",
            "--hypothetical-d",
            "50000",
        ];
        assert!(
            Cli::try_parse_from(base).is_ok(),
            "the base command line must parse without the flag"
        );

        let argv: Vec<&str> = base.iter().copied().chain(["--ttl-tier", "1h"]).collect();
        let err = Cli::try_parse_from(&argv)
            .err()
            .unwrap_or_else(|| panic!("{argv:?} parsed but must be rejected"));

        assert_eq!(err.kind(), clap::error::ErrorKind::UnknownArgument);
    }

    /// The post-add / post-init capability-probe flags were removed outright,
    /// not kept as no-ops: clap rejects each as an unknown argument. Each row
    /// is a command line that parses once its trailing flag is dropped, so the
    /// rejection is attributable to that flag alone.
    #[test]
    fn removed_probe_flags_are_rejected() {
        let provider_add: &[&str] = &[
            "routectl",
            "provider",
            "add",
            "--format",
            "openai-chat",
            "--name",
            "x",
            "--secret-ref",
            "file:///abs/key",
        ];
        let init: &[&str] = &["routectl", "init", "--yes"];
        let rows: &[(&str, &[&str], &str)] = &[
            ("provider add --probe", provider_add, "--probe"),
            ("provider add --no-probe", provider_add, "--no-probe"),
            ("init --probe", init, "--probe"),
            ("init --no-probe", init, "--no-probe"),
        ];

        for (name, base, flag) in rows {
            assert!(
                Cli::try_parse_from(*base).is_ok(),
                "{name}: the base command line must parse without the flag"
            );
            let argv: Vec<&str> = base.iter().copied().chain([*flag]).collect();
            let err = Cli::try_parse_from(&argv)
                .err()
                .unwrap_or_else(|| panic!("{name}: {argv:?} parsed but must be rejected"));
            assert_eq!(
                err.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{name}: {argv:?} rejected with the wrong error kind"
            );
        }
    }

    /// `--scaffold` is mutually exclusive with the wizard-flow flags at the
    /// clap layer, so the fast-path and the guided flow can never be requested
    /// at once.
    #[test]
    fn init_scaffold_conflicts_with_the_wizard_flags() {
        assert!(
            Cli::try_parse_from([
                "routectl",
                "init",
                "--scaffold",
                "--default-model",
                "gpt-4o"
            ])
            .is_err(),
            "--scaffold with --default-model must be rejected"
        );
        assert!(
            Cli::try_parse_from(["routectl", "init", "--scaffold", "--forwarded"]).is_err(),
            "--scaffold with --forwarded must be rejected"
        );
    }

    /// The removed schema-upgrade subcommand has no stub: naming it is a clap
    /// usage error (exit 2), while a sibling `config` subcommand still parses.
    #[test]
    fn the_removed_schema_upgrade_subcommand_is_a_usage_error() {
        let control = Cli::try_parse_from(["routectl", "config", "example"]);
        assert!(
            control.is_ok(),
            "control: a live `config` subcommand parses"
        );

        let err = Cli::try_parse_from(["routectl", "config", "migrate"])
            .expect_err("the removed subcommand must not parse");

        assert_eq!(err.kind(), clap::error::ErrorKind::InvalidSubcommand);
        assert_eq!(err.exit_code(), 2);
    }

    /// `provider add` overwrite is spelled `--overwrite`; the old `--force`
    /// spelling no longer parses on this command.
    #[test]
    fn provider_add_overwrite_parses_and_force_is_rejected() {
        let cli = Cli::parse_from([
            "routectl",
            "provider",
            "add",
            "--format",
            "openai-chat",
            "--name",
            "x",
            "--base-url",
            "http://127.0.0.1:1",
            "--secret-ref",
            "file:///abs/key",
            "--overwrite",
        ]);
        assert!(matches!(
            cli.cmd,
            Cmd::Provider {
                action: ProviderCmd::Add {
                    overwrite: true,
                    ..
                }
            }
        ));

        assert!(
            Cli::try_parse_from([
                "routectl",
                "provider",
                "add",
                "--format",
                "openai-chat",
                "--name",
                "x",
                "--base-url",
                "http://127.0.0.1:1",
                "--secret-ref",
                "file:///abs/key",
                "--force",
            ])
            .is_err(),
            "provider add no longer accepts --force"
        );
    }

    /// Config-load failures surface as a boxed `String` error (see
    /// `load_effective_config -> Result<_, String>`, converted by `?`).
    /// `run`'s `Err` arm prints that error via `Display` (`{e}`), not `Debug`
    /// (`{e:?}`). The messages are deliberately multi-line and actionable, so
    /// `Display` must preserve REAL newlines and add no surrounding quotes or
    /// literal backslash-n -- the escaping `Debug` would introduce.
    #[test]
    fn config_load_error_display_keeps_real_newlines_no_escaping() {
        let message =
            "failed to load config:\n  alias `fast`: blocked by policy\n  alias `cheap`: no route";
        let err: Box<dyn std::error::Error> = message.to_string().into();

        let shown = format!("{err}");
        assert_eq!(
            shown, message,
            "Display must render the raw multi-line message unchanged"
        );
        assert!(shown.contains('\n'), "Display must preserve real newlines");
        assert!(
            !shown.contains("\\n"),
            "Display must not contain a literal backslash-n"
        );
        assert!(
            !shown.starts_with('"') && !shown.ends_with('"'),
            "Display must not wrap the message in quotes"
        );

        let debug = format!("{err:?}");
        assert!(
            debug.contains("\\n") && !debug.contains('\n'),
            "Debug (the old rendering) escapes newlines to literal backslash-n"
        );
    }

    /// `run`'s propagated config-load errors reach `main`'s `Err` arm, whose
    /// old `eprintln!("error: {e}")` printed the loader diagnostic verbatim --
    /// inlining the offending config VALUE (a secret mistyped into a
    /// non-string field) and the local config path. `main` now routes that
    /// Display string through the shared fail-safe redactor before printing.
    /// Pin the call shape: the secret and path are gone, the source
    /// line/column and safe field name survive, and the multi-line rendering
    /// is preserved with real newlines (no literal backslash-n).
    #[test]
    fn main_err_arm_redacts_a_secret_bearing_config_load_error() {
        let raw = "config parse error in `/home/someone/.config/routectl/config.toml`: \
                   TOML parse error at line 5, column 8\n  |\n5 | port = \"sk-live-LEAKED\"\n  \
                   |        ^^^^^^^^^^^^^^^^\ninvalid type: string \"sk-live-LEAKED\", expected u16";
        let err: Box<dyn std::error::Error> = raw.to_string().into();

        let rendered = commands::parse_error_redaction::redact_config_load_error(&err.to_string());

        assert!(!rendered.contains("sk-live-LEAKED"), "{rendered}");
        assert!(!rendered.contains("/home/someone"), "{rendered}");
        assert!(rendered.contains("line 5, column 8"), "{rendered}");
        assert!(rendered.contains("port"), "{rendered}");
        assert!(
            rendered.contains('\n'),
            "real newlines must survive: {rendered}"
        );
        assert!(
            !rendered.contains("\\n"),
            "no literal backslash-n: {rendered}"
        );
    }

    /// The redactor `main` applies is fail-safe: a message it does not
    /// recognize as config-parse/IO passes through unchanged, so a legitimate
    /// multi-line validation error stays actionable and unmangled.
    #[test]
    fn main_err_arm_passes_a_non_config_error_through_unchanged() {
        let message =
            "failed to load config:\n  alias `fast`: blocked by policy\n  alias `cheap`: no route";
        let err: Box<dyn std::error::Error> = message.to_string().into();

        let rendered = commands::parse_error_redaction::redact_config_load_error(&err.to_string());

        assert_eq!(rendered, message, "{rendered}");
    }

    /// `serve --mitm-port` is the argv sibling of `--port`: it must parse to
    /// `Some(n)` when given and to `None` when omitted, alongside the
    /// existing serve flags.
    #[test]
    fn serve_parses_mitm_port_alongside_port() {
        let cli = Cli::parse_from(["routectl", "serve", "--port", "8787", "--mitm-port", "9443"]);
        assert!(matches!(
            cli.cmd,
            Cmd::Serve {
                port: Some(8787),
                mitm_port: Some(9443),
                ..
            }
        ));

        let cli = Cli::parse_from(["routectl", "serve"]);
        assert!(matches!(
            cli.cmd,
            Cmd::Serve {
                port: None,
                mitm_port: None,
                ..
            }
        ));
    }

    /// `--mitm-port` takes a u16: a non-numeric or out-of-range value is a
    /// clap-layer rejection, never a bogus port reaching the config.
    #[test]
    fn serve_rejects_a_non_u16_mitm_port() {
        assert!(Cli::try_parse_from(["routectl", "serve", "--mitm-port", "not-a-port"]).is_err());
        assert!(Cli::try_parse_from(["routectl", "serve", "--mitm-port", "65536"]).is_err());
    }

    /// `--mitm-port 0` is rejected at the clap layer: port 0 binds an
    /// OS-selected port with no readback surface, so the caller would
    /// believe it selected a port it never learns. The paired positive
    /// control proves the range floor sits at exactly 1.
    #[test]
    fn serve_rejects_mitm_port_zero() {
        assert!(
            Cli::try_parse_from(["routectl", "serve", "--mitm-port", "0"]).is_err(),
            "--mitm-port 0 must be a clap-layer rejection"
        );
        assert!(
            Cli::try_parse_from(["routectl", "serve", "--mitm-port", "1"]).is_ok(),
            "positive control: the range floor is 1, not higher"
        );
    }

    /// With a `[mitm]` block present, the override lands on
    /// `config.mitm.listen_port` and touches nothing else.
    #[test]
    fn mitm_port_override_mutates_listen_port_when_mitm_is_present() {
        let mut config = routectl_router::Config {
            mitm: Some(routectl_router::MitmConfig::default()),
            ..routectl_router::Config::default()
        };

        apply_mitm_port_override(&mut config, Some(9443)).expect("override must apply");

        assert_eq!(config.mitm.as_ref().unwrap().listen_port, 9443);
    }
    /// The override with no `[mitm]` block fails closed: nothing would bind
    /// the requested port, so silently ignoring it would let a caller
    /// believe it selected a port that a listener serves. The error names
    /// the missing block.
    #[test]
    fn mitm_port_override_without_a_mitm_block_fails_closed() {
        let mut config = routectl_router::Config::default();
        assert!(config.mitm.is_none(), "positive control: no [mitm] block");

        let err = apply_mitm_port_override(&mut config, Some(9443))
            .expect_err("override with no [mitm] block must be an error");

        let msg = err.to_string();
        assert!(msg.contains("[mitm]"), "must name the missing block: {msg}");
        assert!(msg.contains("--mitm-port"), "must name the flag: {msg}");
    }

    /// No override means no mutation: the config serializes to the same
    /// bytes before and after, so the committed-bytes property (`--mitm-port`
    /// exists so a run never rewrites the file) holds on the default path.
    #[test]
    fn no_mitm_port_override_leaves_the_config_byte_identical() {
        let mut config = routectl_router::Config {
            mitm: Some(routectl_router::MitmConfig::default()),
            ..routectl_router::Config::default()
        };
        let before = toml::to_string(&config).expect("config must serialize");

        apply_mitm_port_override(&mut config, None).expect("None override must be Ok");

        let after = toml::to_string(&config).expect("config must serialize");
        assert_eq!(before, after, "no override must leave the config untouched");
    }

    /// The override runs BEFORE validation, so an override colliding with
    /// `[server] port` is refused by `validate_mitm_config` at startup
    /// rather than discovered as a bind failure.
    #[test]
    fn mitm_port_override_colliding_with_server_port_is_rejected_by_validation() {
        let mut config = routectl_router::Config {
            mitm: Some(routectl_router::MitmConfig::default()),
            ..routectl_router::Config::default()
        };
        routectl_router::validate_mitm_config(&config)
            .expect("positive control: defaults must validate clean");

        let server_port = config.server.port;
        apply_mitm_port_override(&mut config, Some(server_port))
            .expect("the mutation itself must apply; validation owns the refusal");

        let err = routectl_router::validate_mitm_config(&config)
            .expect_err("a listen_port colliding with [server] port must be refused");
        let msg = err.to_string();
        assert!(msg.contains("listen_port"), "msg: {msg}");
        assert!(msg.contains("collides"), "msg: {msg}");
    }

    /// The override-before-validation contract, end to end on the real
    /// loader: a COMMITTED config whose `[mitm] listen_port` collides with
    /// `[server] port` must survive `load_effective_config` (the loader's
    /// shared suite deliberately omits the MITM validator -- it runs in the
    /// router build, after the Serve arm's overrides), stay refused by
    /// `validate_mitm_config` while unrepaired, and validate clean once
    /// `--mitm-port` moves the listener off the collision. If the MITM
    /// validator ever joins the load-time suite, the load assertion here
    /// turns red before the repair path silently breaks.
    #[test]
    #[serial_test::serial]
    fn file_backed_mitm_collision_is_repaired_by_the_override_before_validation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let _xdg = routectl_testkit::ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            format!(
                "version = {}\n[server]\nhost = \"127.0.0.1\"\nport = 8443\n\n\
                 [mitm]\nlisten_port = 8443\n",
                routectl_router::CURRENT_CONFIG_VERSION
            ),
        )
        .expect("write config.toml");

        let mut config = server::load_effective_config(&cfg_path)
            .expect("the loader must not refuse a [mitm] collision a CLI override can repair")
            .config;

        routectl_router::validate_mitm_config(&config)
            .expect_err("positive control: unrepaired, the collision must be refused");

        apply_mitm_port_override(&mut config, Some(9443)).expect("the override must apply");

        routectl_router::validate_mitm_config(&config)
            .expect("the repaired config must validate clean");
        assert_eq!(config.mitm.as_ref().unwrap().listen_port, 9443);
    }

    /// Each window flag selects its own window, and the trailing flags
    /// conflict with `--since` and with every other window flag.
    #[test]
    fn usage_window_flags_select_their_window_and_conflict() {
        use commands::usage::WindowFlag;
        let rows = [
            ("--today", WindowFlag::Today),
            ("--this-week", WindowFlag::ThisWeek),
            ("--this-month", WindowFlag::ThisMonth),
            ("--last-24h", WindowFlag::Last24h),
            ("--last-7d", WindowFlag::Last7d),
            ("--all", WindowFlag::All),
        ];
        let plain = Cli::try_parse_from(["routectl", "usage"]).expect("parses");
        assert_eq!(usage_window(&plain.cmd), WindowFlag::None);
        for (flag, window) in rows {
            let cli = Cli::try_parse_from(["routectl", "usage", flag]).expect(flag);
            assert_eq!(usage_window(&cli.cmd), window, "{flag}");
        }
        for trailing in ["--last-24h", "--last-7d"] {
            let since = ["routectl", "usage", trailing, "--since", "2026-06-01"];
            assert!(Cli::try_parse_from(since).is_err(), "{trailing} --since");
            for (other, _) in rows {
                if other == trailing {
                    continue;
                }
                let argv = ["routectl", "usage", trailing, other];
                let err = Cli::try_parse_from(argv).expect_err(other);
                assert_eq!(
                    err.kind(),
                    clap::error::ErrorKind::ArgumentConflict,
                    "{trailing} {other}"
                );
            }
        }
    }

    /// `--by` accepts exactly the shared grouping tokens, each parsing to its
    /// own grouping, and nothing else; an absent `--by` leaves the grouping
    /// unset (the report then groups by model).
    #[test]
    fn usage_by_accepts_exactly_the_shared_grouping_tokens() {
        let by = |argv: &[&str]| match Cli::try_parse_from(argv).map(|cli| cli.cmd) {
            Ok(Cmd::Usage { by, .. }) => Ok(by),
            Ok(other) => panic!("parsed as another command: {other:?}"),
            Err(err) => Err(err.kind()),
        };
        for dim in GroupDim::ALL {
            let token = dim.as_str();
            assert_eq!(
                by(&["routectl", "usage", "--by", token]),
                Ok(Some(dim)),
                "{token}"
            );
        }
        assert_eq!(by(&["routectl", "usage"]), Ok(None));
        for token in ["upstream", "Model", "", "seats"] {
            assert_eq!(
                by(&["routectl", "usage", "--by", token]),
                Err(clap::error::ErrorKind::InvalidValue),
                "{token:?}"
            );
        }
        let help = <Cli as clap::CommandFactory>::command()
            .find_subcommand("usage")
            .expect("usage subcommand")
            .get_arguments()
            .find(|arg| arg.get_id() == "by")
            .expect("--by argument")
            .get_possible_values()
            .iter()
            .map(|value| value.get_name().to_string())
            .collect::<Vec<_>>();
        assert_eq!(help, GroupDim::ALL.map(|dim| dim.as_str().to_string()));
    }

    #[test]
    fn usage_detail_help_names_every_detail_column() {
        let help = <Cli as clap::CommandFactory>::command()
            .find_subcommand("usage")
            .expect("usage subcommand")
            .get_arguments()
            .find(|arg| arg.get_id() == "detail")
            .and_then(|arg| arg.get_help().map(ToString::to_string))
            .expect("--detail help");
        for col in commands::usage::DETAIL_HEADERS {
            assert!(help.contains(col), "--detail help omits {col}: {help}");
        }
        assert!(help.contains("p50/p90/p99"), "{help}");
        assert!(!help.contains("p95"), "{help}");
    }

    fn subcommand_help(name: &str) -> (String, String, String) {
        let mut root = <Cli as clap::CommandFactory>::command();
        let sub = root.find_subcommand_mut(name).expect("subcommand");
        let summary = sub.get_about().expect("summary").to_string();
        let prose = sub.get_long_about().expect("long help").to_string();
        (summary, prose, sub.render_long_help().to_string())
    }

    #[test]
    fn login_help_names_no_fixed_path_or_provider_subset_and_labels_gemini_and_xai() {
        let (summary, prose, rendered) = subcommand_help("login");

        assert!(
            summary.starts_with("Sign in to a provider account"),
            "{summary}"
        );
        assert!(prose.contains("routectl config folder"), "{prose}");
        for stale in ["credentials.json", "~/.config", "seat"] {
            assert!(!prose.contains(stale), "{stale:?} in: {prose}");
        }
        for id in routectl_auth::oauth::known_provider_ids() {
            assert_eq!(
                prose.contains(id),
                ["antigravity", "xai"].contains(id),
                "{id} in prose: {prose}"
            );
            assert!(rendered.contains(id), "possible value {id}: {rendered}");
        }
        assert!(
            prose.contains(
                "`antigravity` (Gemini) and `xai` (Grok) logins are under development, not ready to use"
            ),
            "{prose}"
        );
        assert!(
            prose.contains("exits 0") && prose.contains("`--yes`"),
            "{prose}"
        );
    }

    #[test]
    fn doctor_help_names_the_provider_check_and_the_running_server() {
        let (summary, prose, rendered) = subcommand_help("doctor");

        assert!(summary.starts_with("Check the config"), "{summary}");
        assert!(
            prose.contains("each configured provider can be reached"),
            "{prose}"
        );
        assert!(prose.contains("sends no model request"), "{prose}");
        assert!(
            prose.contains("asks the running routectl server for its needs-attention list"),
            "{prose}"
        );
        assert!(prose.contains("Exits 0 when no check fails"), "{prose}");
        assert!(rendered.contains("--json"), "{rendered}");
    }

    /// `--opening-accuracy` is opt-in and exclusive with the other report
    /// modes; it takes the same window flags as the default report.
    #[test]
    fn usage_opening_accuracy_is_opt_in_and_exclusive_with_other_reports() {
        let plain = Cli::try_parse_from(["routectl", "usage", "--today"]).expect("parses");
        assert!(matches!(
            plain.cmd,
            Cmd::Usage {
                opening_accuracy: false,
                ..
            }
        ));
        let report = Cli::try_parse_from([
            "routectl",
            "usage",
            "--opening-accuracy",
            "--since",
            "2026-09-25",
            "--until",
            "2026-09-26",
        ])
        .expect("parses");
        assert!(matches!(
            report.cmd,
            Cmd::Usage {
                opening_accuracy: true,
                ..
            }
        ));
        for other in [
            ["--by", "model"].as_slice(),
            ["--detail"].as_slice(),
            ["--k-calibration"].as_slice(),
        ] {
            let mut argv = vec!["routectl", "usage", "--opening-accuracy", "--all"];
            argv.extend_from_slice(other);
            assert!(Cli::try_parse_from(argv).is_err(), "{other:?}");
        }
    }

    /// One row: the subcommand path, the rest of a parseable command line,
    /// and whether the command reads the config.
    type ReadsConfigRow = (&'static str, &'static [&'static str], bool);

    const READS_CONFIG_ROWS: &[ReadsConfigRow] = &[
        ("serve", &[], true),
        ("login", &["anthropic"], true),
        ("test", &["fast"], true),
        ("config check", &[], true),
        ("config show", &[], true),
        ("config set", &["server.port", "1"], true),
        ("config unset", &["server.port"], true),
        ("init", &[], true),
        (
            "provider add",
            &["--format", "openai-chat", "--name", "p"],
            true,
        ),
        ("provider probe", &[], true),
        (
            "prompt-size",
            &["--alias", "a", "--request", "r.json"],
            true,
        ),
        ("usage", &[], true),
        ("usage downgrade", &["--to", "22"], true),
        ("rc env", &[], true),
        ("rc regen-ca", &[], true),
        ("capability purge", &["p#m", "web_search"], true),
        ("logout", &["anthropic"], false),
        ("refresh", &["anthropic"], false),
        ("whoami", &[], false),
        ("config example", &[], false),
        ("catalog", &[], false),
        ("prices refresh", &[], false),
        ("doctor", &[], false),
    ];

    /// Every runnable subcommand path clap knows, `help` excluded. A
    /// command that also runs without a subcommand (`usage`) is listed
    /// itself as well as its children.
    fn leaf_subcommand_paths(command: &clap::Command, prefix: &str, out: &mut Vec<String>) {
        for sub in command.get_subcommands() {
            let name = sub.get_name();
            if name == "help" {
                continue;
            }
            let path = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix} {name}")
            };
            if sub.has_subcommands() {
                if !sub.is_subcommand_required_set() {
                    out.push(path.clone());
                }
                leaf_subcommand_paths(sub, &path, out);
            } else {
                out.push(path);
            }
        }
    }

    #[test]
    fn reads_config_classifies_every_leaf_subcommand() {
        let mut failures = Vec::new();
        for (path, rest, expected) in READS_CONFIG_ROWS {
            let mut argv = vec!["routectl"];
            argv.extend(path.split(' '));
            argv.extend_from_slice(rest);
            match Cli::try_parse_from(&argv) {
                Ok(cli) if reads_config(&cli.cmd) == *expected => {}
                Ok(_) => failures.push(format!("{path}: reads_config is {}", !expected)),
                Err(e) => failures.push(format!("{path}: {argv:?} does not parse: {e}")),
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// The classification table above names every subcommand clap accepts,
    /// so a new one cannot go untested.
    #[test]
    fn reads_config_table_covers_every_subcommand() {
        use clap::CommandFactory;
        let mut leaves = Vec::new();
        leaf_subcommand_paths(&Cli::command(), "", &mut leaves);
        assert!(
            leaves.iter().any(|leaf| leaf == "usage")
                && leaves.iter().any(|leaf| leaf == "usage downgrade")
                && leaves.iter().any(|leaf| leaf == "config check"),
            "positive control: the walk reaches nested and bare-runnable commands: {leaves:?}"
        );

        let missing: Vec<&String> = leaves
            .iter()
            .filter(|leaf| !READS_CONFIG_ROWS.iter().any(|(path, _, _)| path == leaf))
            .collect();

        assert!(missing.is_empty(), "unclassified subcommands: {missing:?}");
    }

    /// `usage downgrade` takes `--to 22` through `--to 16` and nothing else,
    /// and the report flags do not mix with it.
    #[test]
    fn usage_downgrade_parses_only_the_supported_targets() {
        for target in [22_i64, 21, 20, 19, 18, 17, 16] {
            let value = target.to_string();
            let parsed = Cli::try_parse_from(["routectl", "usage", "downgrade", "--to", &value])
                .expect("parses");
            assert!(
                matches!(
                    parsed.cmd,
                    Cmd::Usage {
                        action: Some(UsageCmd::Downgrade { to, db: None }),
                        ..
                    } if to == target
                ),
                "--to {target}"
            );
        }
        for argv in [
            ["routectl", "usage", "downgrade", "--to", "15"].as_slice(),
            ["routectl", "usage", "downgrade", "--to", "23"].as_slice(),
            ["routectl", "usage", "downgrade"].as_slice(),
            ["routectl", "usage", "--today", "downgrade", "--to", "16"].as_slice(),
        ] {
            assert!(Cli::try_parse_from(argv).is_err(), "{argv:?}");
        }
        let plain = Cli::try_parse_from(["routectl", "usage", "--today"]).expect("parses");
        assert!(matches!(plain.cmd, Cmd::Usage { action: None, .. }));
    }
}
