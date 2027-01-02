//! Router construction from a parsed config: the validation gauntlet run
//! on every build. Split out of `serve` so the reload coordinator depends
//! on this builder directly, keeping the serve <-> reload edge one-way.

use std::sync::Arc;

use routectl_auth::SecretStore;
use routectl_core::{Error, Result, sanitize_for_log_with_cap};
use routectl_router::{Config, KnownPoolMembers, Router};

use crate::commands::config::MAX_REPORTED_LINE_CHARS;

/// Log-safe rendering of an advisory validator warning.
///
/// Every advisory validator interpolates operator-written table keys into
/// its message, and a `%`-rendered tracing field reaches the log line
/// verbatim -- so a `[models.X]` nickname bearing a newline plus an ANSI
/// sequence would forge a startup log record. Same filter and same ceiling
/// the `config check` and doctor renders of these very messages apply, so
/// all three surfaces bound the line identically.
fn sanitize_warning_for_log(warning: &str) -> String {
    sanitize_for_log_with_cap(warning, MAX_REPORTED_LINE_CHARS)
}

/// Log every advisory config finding at WARN, one line per finding, each
/// named by its category so the line points at the surface to go look at.
///
/// Called once at serve startup and once per accepted config reload, never
/// from the router build itself: the build also runs on every credentials
/// seat-set change, which would repeat findings about a config that did not
/// change.
pub fn log_advisory_warnings(config: &Config) {
    let categories: [(&str, Vec<String>); 5] = [
        (
            "codex identity warning",
            routectl_router::codex_identity_warnings(config),
        ),
        // A cloud-code Gemini entry pinned to the production Cloud Code host
        // keeps that pin, but the lane default is the daily host.
        (
            "cloud-code host warning",
            routectl_router::cloudcode_host_warnings(config),
        ),
        // A cloud-code Gemini model entry pinning an upstream id Google has
        // deprecated server-side still serves, but not what the id names.
        (
            "cloud-code model warning",
            routectl_router::cloudcode_model_warnings(config),
        ),
        (
            "auth-reserved header warning",
            routectl_router::auth_reserved_header_warnings(config),
        ),
        (
            "payload_extras warning",
            routectl_router::payload_extras_warnings(config),
        ),
    ];
    for (category, warnings) in categories {
        for warning in warnings {
            tracing::warn!(warning = %sanitize_warning_for_log(&warning), "{category}");
        }
    }
}

/// Build a `Router` from the parsed config + a shared
/// `Arc<dyn SecretStore>`. The store is hoisted out of this function
/// (the caller passes it in) so a hot-reload config change that
/// triggers a Router rebuild reuses the SAME store handle, preserving
/// the OAuthStore in-memory token cache and the per-provider
/// single-flight refresh mutex across rebuilds.
pub async fn build_router_from_config(
    config: Arc<Config>,
    secrets: Arc<dyn SecretStore>,
) -> Result<Router> {
    build_router_with_known_members(config, secrets, None).await
}

/// [`build_router_from_config`], taking the pool members in `known` over from
/// the live router instead of probing their logins.
pub async fn build_router_with_known_members(
    config: Arc<Config>,
    secrets: Arc<dyn SecretStore>,
    known: Option<KnownPoolMembers>,
) -> Result<Router> {
    let opts =
        routectl_router::BuildOptions::new().with_normalize_tools(config.cache.normalize_tools);
    #[cfg(test)]
    let opts = test_build_options::current().unwrap_or(opts);
    let opts = opts.with_known_pool_members(known.map(Arc::new));
    build_router_with_options(config, secrets, opts).await
}

/// Build options a test installs for every router built inside one task,
/// boot and reload rebuilds alike, so a provider the reload rebuilds keeps
/// the test's loopback and scratch-jar seams.
#[cfg(test)]
pub mod test_build_options {
    tokio::task_local! {
        pub static OPTIONS: routectl_router::BuildOptions;
    }

    /// `work` with the options installed here, for a task spawned from inside
    /// the scope: a spawned task does not inherit them.
    pub fn carried<F: Future>(work: F) -> impl Future<Output = F::Output> {
        let options = current();
        async move {
            match options {
                Some(options) => OPTIONS.scope(options, work).await,
                None => work.await,
            }
        }
    }

    pub(super) fn current() -> Option<routectl_router::BuildOptions> {
        OPTIONS.try_with(Clone::clone).ok()
    }
}

/// [`build_router_from_config`] with every openai-responses provider's cookie
/// jar at `cookie_path` instead of the default resolution, which reads
/// `ROUTECTL_COOKIE_FILE` and the config folder, and with the jar save on
/// drop on or off as `persist_cookie_jar` says.
///
/// `cookie_path` must sit in a scratch folder the caller holds at least until
/// this returns, since the jar loads synchronously here. With the save on,
/// the caller must also hold that folder until the dropped providers' saves
/// have drained, or a late save recreates it. The save may be off only for a
/// caller that never asserts a jar save or reload.
#[cfg(test)]
pub async fn build_router_from_config_with_cookie_path_for_tests(
    config: Arc<Config>,
    secrets: Arc<dyn SecretStore>,
    cookie_path: std::path::PathBuf,
    persist_cookie_jar: bool,
) -> Result<Router> {
    let opts = routectl_router::BuildOptions::new()
        .with_normalize_tools(config.cache.normalize_tools)
        .with_cookie_path_for_tests(cookie_path)
        .with_persist_cookie_jar(persist_cookie_jar);
    build_router_with_options(config, secrets, opts).await
}

async fn build_router_with_options(
    config: Arc<Config>,
    secrets: Arc<dyn SecretStore>,
    opts: routectl_router::BuildOptions,
) -> Result<Router> {
    // The whole shared validation suite, in its one deterministic order,
    // BEFORE any construction. Running the suite rather than a hand-picked
    // subset is what keeps this builder's accept set identical to the one
    // `config check` and the `serve` pre-parse gate report: a programmatic
    // caller that reaches this function directly (tests, a library embedder)
    // otherwise builds a Router whose invalid config sits inert.
    if let Some(first) = routectl_router::collect_config_validation(&config)
        .errors
        .into_iter()
        .next()
    {
        return Err(Error::Config(first));
    }

    // Reject an incoherent `[mitm]` block (a listen_port colliding with
    // [server] port) at startup. NOT part of the shared suite -- it is
    // specific to this router-build path. A no-op (`Ok(())`) when `[mitm]` is absent --
    // gated here on `mitm.is_some()` purely for readability at the call
    // site, since the validator itself already treats absence as
    // trivially valid.
    if config.mitm.is_some() {
        routectl_router::validate_mitm_config(&config)?;
    }

    let mut router = Router::new(config.clone());

    // v0.6.0: walk `[models]` once, building one provider per unique
    // non-Bedrock provider entry (cached) and one provider per Bedrock
    // model. Failures are collected and only fatal when an `[aliases]`
    // chain references a model whose provider failed to build.
    router.install_known_pool_members(opts.known_pool_members.clone());
    let built = routectl_router::build_resolved_models_reported(&config, secrets, opts).await?;
    let (resolved_models, failed) = (built.models, built.failed);
    // Retain what the build observed about each pool BEFORE the resolved table
    // is installed: a degraded pool is invisible to config alone, so the read
    // side has to be handed the build's own observation.
    router.install_pool_reports(built.pool_reports);
    router.install_login_readings(built.login_readings);
    router.install_load_failures(built.load_failures);
    router.install_resolved_models(resolved_models);

    // Provider build failures are normally non-fatal (an operator
    // may have an unused-but-declared model whose provider creds
    // aren't set in the current environment). But a failed model
    // that an `[aliases.*]` entry actually references is a real
    // misconfiguration -- without this guard, the server starts
    // "healthy" and the first real request hits `Error::UnknownAlias`
    // at dispatch time, with no configuration-error breadcrumb to
    // follow. Fail loudly here so operators see the issue at startup,
    // not at first traffic. An entry that is itself an alias key
    // references that alias, never the model of the same name.
    if !failed.is_empty() {
        let failed_models: std::collections::HashSet<&str> =
            failed.iter().map(|(n, _)| n.as_str()).collect();
        let mut used_models: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut blocking: Vec<String> = Vec::new();
        for (alias, entry) in &config.aliases {
            for nick in entry.nicknames() {
                if failed_models.contains(nick) && !config.aliases.contains_key(nick) {
                    used_models.insert(nick);
                    blocking.push(format!("alias `{alias}` -> model `{nick}`"));
                }
            }
        }
        if !blocking.is_empty() {
            let detail = failed
                .iter()
                .filter(|(n, _)| used_models.contains(n.as_str()))
                .map(|(n, e)| format!("  - {n}: {e}"))
                .collect::<Vec<_>>()
                .join("\n");
            return Err(Error::Config(format!(
                "{} model(s) failed to build AND are referenced by routes:\n{}\n\
                 affected routes:\n  {}",
                used_models.len(),
                detail,
                blocking.join("\n  "),
            )));
        }
    }

    Ok(router)
}

#[cfg(test)]
#[path = "router_build_tests.rs"]
mod router_build_tests;

#[cfg(test)]
#[path = "advisory_cadence_tests.rs"]
mod advisory_cadence_tests;

#[cfg(all(test, unix))]
#[path = "router_build_cookie_path_tests.rs"]
mod router_build_cookie_path_tests;
