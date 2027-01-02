//! Doctor section producers.

use std::fmt::Write as _;
use std::path::Path;

use routectl_auth::UnreadableLogins;
use routectl_auth::oauth::types::TokenRecord;
use routectl_core::{render_operator_name, sanitize_for_log_with_cap};
use routectl_router::{
    ActivationEntry, ActivationStatus, CONFIG_VERSION_REMEDIATION, CURRENT_CONFIG_VERSION,
    ConfigVersionError, FillSource, Finding, PriceDimension, PriceTableDates, Status, TuningRow,
    UnresolvedReason, compute_activation, preflight_config_version,
};

use routectl_router::prices::{PriceSource, TableDate};

use crate::commands::config::MAX_REPORTED_LINE_CHARS;
use crate::commands::config_effective::{tuning_kind, tuning_overrides};
use crate::commands::pricing::{
    CacheWriteSpellingConflict, dimension_label, missing_equivalence_dimensions,
};
use crate::commands::probe::{UNKNOWN_OAUTH_PROVIDER_REASON, login_hint_for, probe_finding};
use crate::commands::rerun::{
    RerunCommand, SeatSurface, backtick_quotable, no_exact_login_sentence, seat_login_command,
    seat_login_hint,
};
use crate::commands::seat_report::{
    PoolHealth, PoolRow, describe_pool, describe_row, pool_rows, safe, stored_seat_pool_rows,
};
use crate::server::reload_failure::ReloadFailureSnapshot;

use super::gather::{SecretCheck, SecretPresence};
use super::served::{
    SeatFix, parked_seat_finding, unknown_provider_sentence, unusable_seat_finding,
};
use super::{DoctorContext, KnobRow, LegacyFolder, PricingRow};

/// Probe section: one finding per configured provider, mapped from its
/// read-only reachability outcome through the shared `probe_finding` seam so
/// the doctor battery and `provider probe` never diverge on status, detail,
/// or remediation.
pub(super) fn section_probe(ctx: &DoctorContext) -> Vec<Finding> {
    ctx.probe_results
        .iter()
        .map(|(name, outcome)| {
            let hint = login_hint_for(&ctx.config, name, ctx.login_config.as_deref());
            probe_finding(&render_operator_name(name), outcome, hint.as_deref())
        })
        .collect()
}

pub(super) fn section_inventory(ctx: &DoctorContext) -> Vec<Finding> {
    let state = compute_activation(&ctx.probes, &ctx.config);
    state
        .iter()
        .map(|(id, entry)| inventory_finding(id, entry, ctx.unreadable_logins()))
        .collect()
}

fn inventory_finding(
    id: &str,
    entry: &ActivationEntry,
    unreadable: Option<UnreadableLogins>,
) -> Finding {
    let (status, detail, remediation) = match entry.status {
        ActivationStatus::Activated => (
            Status::Pass,
            format!("credential present and usable ({})", entry.provider_kind),
            None,
        ),
        ActivationStatus::Unresolved { reason } => {
            if entry.referenced_by_aliases {
                (
                    Status::Warn,
                    format!(
                        "a configured route depends on this provider but it is not usable ({reason})"
                    ),
                    Some(inventory_remediation(id, reason, unreadable)),
                )
            } else {
                (
                    Status::Pass,
                    format!("not activated ({reason}); no configured route depends on it"),
                    None,
                )
            }
        }
        _ => (
            Status::Warn,
            "activation state not recognized by this build".to_string(),
            Some("upgrade routectl to a newer build".to_string()),
        ),
    };
    Finding {
        section: "inventory",
        name: id.to_string(),
        status,
        detail,
        remediation,
    }
}

fn inventory_remediation(
    id: &str,
    reason: UnresolvedReason,
    unreadable: Option<UnreadableLogins>,
) -> String {
    match reason {
        UnresolvedReason::OauthStoreUnavailable => {
            unreadable.unwrap_or(UnreadableLogins::Damaged).advice()
        }
        UnresolvedReason::NotCataloged => {
            "no `[providers.X]` block in this build can declare this provider's kind; \
             rebuild routectl with the owning cargo feature enabled"
                .to_string()
        }
        _ => format!("run `routectl login {id}` to activate this provider"),
    }
}

pub(super) fn section_version(ctx: &DoctorContext) -> Vec<Finding> {
    let binary = ctx.binary_version;
    // A config the daemon accepted already passed the version preflight at
    // load, so its own version is the served schema.
    let version = match (ctx.accepted_config_version, &ctx.raw_config) {
        (Some(accepted), _) => Ok(accepted),
        (None, Some(raw)) => preflight_config_version(raw),
        (None, None) => {
            return vec![Finding {
                section: "version",
                name: "config schema".to_string(),
                status: Status::Warn,
                detail: format!("config file could not be read; binary routectl {binary}"),
                remediation: Some("run `routectl init` to create a config".to_string()),
            }];
        }
    };

    let finding = match version {
        Ok(found) => {
            if let Some(err) = &ctx.config_load_error {
                // The preflight only reads the `version` key and returns Ok
                // on a TOML syntax error or an unknown/legacy key, deferring
                // the real cause to the typed load doctor never runs. When
                // that load failed for a non-version reason, the config is
                // broken -- report it rather than pass on the raw version.
                Finding {
                    section: "version",
                    name: "config schema".to_string(),
                    status: Status::Fail,
                    detail: format!("config could not be loaded: {err}"),
                    remediation: Some(
                        "resolve the config error above, then re-run `routectl doctor`".to_string(),
                    ),
                }
            } else {
                Finding {
                    section: "version",
                    name: "config schema".to_string(),
                    status: Status::Pass,
                    detail: format!(
                        "config schema v{found}; binary routectl {binary} (expects v{CURRENT_CONFIG_VERSION})"
                    ),
                    remediation: None,
                }
            }
        }
        Err(ConfigVersionError::TooOld { found, supported }) => Finding {
            section: "version",
            name: "config schema".to_string(),
            status: Status::Fail,
            detail: format!("config schema v{found}, this binary expects v{supported}"),
            remediation: Some(CONFIG_VERSION_REMEDIATION.to_string()),
        },
        Err(ConfigVersionError::Missing { supported }) => Finding {
            section: "version",
            name: "config schema".to_string(),
            status: Status::Fail,
            detail: format!("config schema version missing, this binary expects v{supported}"),
            remediation: Some(CONFIG_VERSION_REMEDIATION.to_string()),
        },
        Err(ConfigVersionError::TooNew(err)) => Finding {
            section: "version",
            name: "config schema".to_string(),
            status: Status::Fail,
            detail: format!(
                "config schema v{}, newer than the v{} this binary supports",
                err.found, err.supported
            ),
            remediation: Some(
                "upgrade routectl to a build that understands this config".to_string(),
            ),
        },
    };
    vec![finding]
}

/// The section every seat-pool finding is filed under.
pub(super) const POOLS_SECTION: &str = "pools";

/// One remediation string for every validator advisory. The warning texts
/// carry their own fix instructions, so a per-warning remediation would
/// duplicate them; this points at the advisory itself instead.
const WARNING_REMEDIATION: &str =
    "review the advisory, then re-run `routectl doctor` after fixing the config";

/// Config-check section: the STATIC validator suite (reused via
/// `validation_report`) rendered as findings -- both halves, errors as Fail
/// and advisories as Warn -- plus a read-only secret-presence scan. Resolves
/// no secret value and refreshes no credential; every message names the
/// scheme, never the value or ref.
pub(super) fn section_config(ctx: &DoctorContext) -> Vec<Finding> {
    let mut findings: Vec<Finding> = ctx
        .reload_failure
        .map(reload_failure_finding)
        .into_iter()
        .chain(leftover_catalog_files_finding(&ctx.leftover_catalog_files))
        .collect();
    findings.extend(ctx.legacy_folders.iter().filter_map(legacy_folder_finding));
    if ctx.config_load_error.is_some() {
        findings.push(Finding {
            section: "config",
            name: "validation".to_string(),
            status: Status::Warn,
            detail: "config validation skipped: config could not be parsed".to_string(),
            remediation: Some(
                "resolve the config error above, then re-run `routectl doctor`".to_string(),
            ),
        });
        findings.extend(secret_findings(ctx));
        return findings;
    }
    let report = crate::commands::config::validation_report(&ctx.config, ctx.raw_config.as_deref());
    if report.errors.is_empty() && report.warnings.is_empty() {
        findings.push(Finding {
            section: "config",
            name: "validation".to_string(),
            status: Status::Pass,
            detail: "config passes the static validator suite".to_string(),
            remediation: None,
        });
    }
    for err in report.errors {
        findings.push(Finding {
            section: "config",
            name: "validation".to_string(),
            status: Status::Fail,
            // Every validator formats operator-written table keys into its
            // message, so this one render point control-char-filters the
            // whole suite's output: a key bearing a newline plus an ANSI
            // sequence would otherwise forge a fabricated finding line in
            // the human render. The cap is shared with `config check` so a
            // long-but-legitimate advisory is not truncated on one surface
            // and whole on the other.
            detail: sanitize_for_log_with_cap(&err, MAX_REPORTED_LINE_CHARS),
            remediation: Some(
                "fix the config error above, then re-run `routectl doctor`".to_string(),
            ),
        });
    }
    for warning in report.warnings {
        findings.push(Finding {
            section: "config",
            name: "validation".to_string(),
            status: Status::Warn,
            detail: sanitize_for_log_with_cap(&warning, MAX_REPORTED_LINE_CHARS),
            remediation: Some(WARNING_REMEDIATION.to_string()),
        });
    }
    findings.extend(secret_findings(ctx));
    findings
}

/// Files left in the old config folder, or a folder that could not be listed.
/// The folder is named only by its home-free display: the served panel must
/// not carry the account's home directory. Basenames are operator-controlled,
/// so each is control-char-filtered before it reaches the one-line human
/// render.
fn legacy_folder_finding(folder: &LegacyFolder) -> Option<Finding> {
    // Named by variable, without `~`, `$` or `%`: one wording has to be
    // right for every old folder on every OS, home path never printed.
    const NEW_FOLDER: &str = "the folder routectl reads now (routectl under XDG_CONFIG_HOME \
                              when that is an absolute path, else .config/routectl in your \
                              home folder)";
    let (detail, remediation) = match folder {
        LegacyFolder::Absent => return None,
        LegacyFolder::Entries {
            display,
            names,
            more,
            has_config,
        } => (
            legacy_entries_detail(display, names, *more, *has_config),
            format!(
                "move what you still need from {display} to {NEW_FOLDER}, then remove the old folder"
            ),
        ),
        LegacyFolder::InspectError { display, kind } => (
            format!(
                "could not list {display} ({kind}), so files routectl no longer reads may be \
                 left there"
            ),
            format!("check that {display} is a readable folder"),
        ),
    };
    Some(Finding {
        section: "config",
        name: "legacy folder".to_string(),
        status: Status::Warn,
        detail,
        remediation: Some(remediation),
    })
}

fn legacy_entries_detail(display: &str, names: &[String], more: usize, has_config: bool) -> String {
    let listed = names
        .iter()
        .map(|name| render_operator_name(name))
        .collect::<Vec<_>>()
        .join(", ");
    let mut detail = format!("{display} still holds {listed}");
    if more > 0 {
        let _ = write!(detail, " and {more} more");
    }
    detail.push_str("; routectl does not read them");
    if has_config {
        detail.push_str(", and its config.toml is not the config in use");
    }
    detail
}

/// The daemon refused its last config reload and still serves the
/// config it loaded before. Names only the closed class and the age: the
/// loader's own error can carry config values and paths, and the CLI doctor,
/// which reads the files itself, is where the operator sees it.
fn reload_failure_finding(failure: ReloadFailureSnapshot) -> Finding {
    Finding {
        section: "config",
        name: "reload".to_string(),
        status: Status::Warn,
        detail: format!(
            "last config reload rejected ({}) {} ago; the daemon is serving the previously loaded config",
            failure.class.as_str(),
            format_age(failure.age_ms),
        ),
        remediation: Some(
            "run `routectl config check` to see why the on-disk config was refused, \
             fix it, and save it again to trigger a reload"
                .to_string(),
        ),
    }
}

/// The catalog files still in the config folder that routectl no longer
/// reads; `None` when there are none. Informational: a leftover file changes
/// nothing, so the finding is a Pass and never moves the exit code.
fn leftover_catalog_files_finding(present: &[&str]) -> Option<Finding> {
    if present.is_empty() {
        return None;
    }
    Some(Finding {
        section: "config",
        name: "leftover catalog files".to_string(),
        status: Status::Pass,
        detail: format!(
            "the config folder still holds {}; routectl no longer reads them",
            present.join(", ")
        ),
        remediation: Some(
            "prices now come from `routectl prices refresh` and `[models.X.pricing]`; \
             remove these files when you no longer need them"
                .to_string(),
        ),
    })
}

const MS_PER_SEC: i64 = 1_000;
const SECS_PER_MIN: i64 = 60;
const SECS_PER_HOUR: i64 = 60 * SECS_PER_MIN;
const SECS_PER_DAY: i64 = 24 * SECS_PER_HOUR;

/// A coarse human age: whole seconds, minutes, hours, or days.
fn format_age(age_ms: i64) -> String {
    let secs = age_ms / MS_PER_SEC;
    match secs {
        ..SECS_PER_MIN => format!("{secs}s"),
        SECS_PER_MIN..SECS_PER_HOUR => format!("{}m", secs / SECS_PER_MIN),
        SECS_PER_HOUR..SECS_PER_DAY => format!("{}h", secs / SECS_PER_HOUR),
        _ => format!("{}d", secs / SECS_PER_DAY),
    }
}

fn secret_findings(ctx: &DoctorContext) -> impl Iterator<Item = Finding> {
    ctx.secret_checks
        .iter()
        .map(|check| secret_finding(check, ctx.unreadable_logins()))
}

/// `unreadable` is why the file with the stored logins cannot be read.
pub(super) fn secret_finding(check: &SecretCheck, unreadable: Option<UnreadableLogins>) -> Finding {
    let (status, detail, remediation) = match check.presence {
        SecretPresence::Present => (
            Status::Pass,
            format!("{} reference resolves", check.scheme),
            None,
        ),
        SecretPresence::Missing => (
            Status::Warn,
            format!("{} reference does not resolve", check.scheme),
            Some(missing_remediation(check)),
        ),
        SecretPresence::Expired => (
            Status::Warn,
            format!("{} credential is expired", check.scheme),
            Some(check_login_remediation(check)),
        ),
        SecretPresence::StoreUnavailable => (
            Status::Warn,
            "oauth credential store is unavailable".to_string(),
            Some(unreadable.unwrap_or(UnreadableLogins::Damaged).advice()),
        ),
        SecretPresence::UnknownOauthProvider => (
            Status::Warn,
            UNKNOWN_OAUTH_PROVIDER_REASON.to_string(),
            Some(unknown_provider_sentence(&check.provider, check.setting)),
        ),
        SecretPresence::Unreadable => (
            Status::Warn,
            format!("{} reference exists but is not readable", check.scheme),
            Some("check the permissions on the referenced secret file".to_string()),
        ),
        SecretPresence::Invalid => (
            Status::Fail,
            format!("{} reference could not be parsed", check.scheme),
            Some("correct this provider's secret reference".to_string()),
        ),
    };
    Finding {
        section: "config",
        name: render_operator_name(&check.provider).into_owned(),
        status,
        detail,
        remediation,
    }
}

fn missing_remediation(check: &SecretCheck) -> String {
    match check.scheme {
        "oauth://" => check_login_remediation(check),
        "env://" => "set the environment variable this provider references".to_string(),
        "file://" => "create the secret file this provider references".to_string(),
        _ => "provide a resolvable secret reference for this provider".to_string(),
    }
}

fn check_login_remediation(check: &SecretCheck) -> String {
    check.oauth_id.as_ref().map_or_else(
        || oauth_login_remediation(None, None),
        |provider| {
            SeatFix::for_oauth_ref(
                &check.provider,
                check.setting,
                provider.clone(),
                check.oauth_label.clone(),
            )
            .remediation()
        },
    )
}

/// The remediation line naming [`oauth_login_command`] for an
/// `oauth://<provider>[#<label>]` ref, the generic form when the ref names
/// no provider, or the sentence naming why the seat's command cannot be
/// printed when it has no exact form or cannot sit inside backticks.
pub(super) fn oauth_login_remediation(provider: Option<&str>, label: Option<&str>) -> String {
    provider.map_or_else(
        || "run `routectl login <provider>`".to_string(),
        |provider| {
            backtick_quotable(oauth_login_command(provider, label)).map_or_else(
                || no_exact_login_sentence(provider, label, None, SeatSurface::Configured).into(),
                |command| format!("run `{command}`"),
            )
        },
    )
}

/// The `routectl login` command that stores a fresh credential for an
/// `oauth://<provider>[#<label>]` ref, with no `--config`: the daemon that
/// serves it knows no config path, and the bare form is what doctor has
/// always printed. A labeled seat needs `--label`, or the bare form would log
/// in the default seat and leave this one unchanged. `None` when a value has
/// no exact printable form.
pub(super) fn oauth_login_command(provider: &str, label: Option<&str>) -> Option<String> {
    seat_login_command(provider, label, None)
}

/// Orphan-secret section: each managed secret file not referenced by any
/// provider is a Warn. Read-only and non-destructive -- a stored secret is
/// never auto-deleted.
pub(super) fn section_secret_orphans(ctx: &DoctorContext) -> Vec<Finding> {
    ctx.orphan_secrets
        .iter()
        .map(|name| Finding {
            section: "secrets",
            name: name.clone(),
            status: Status::Warn,
            detail: "stored secret is not referenced by any provider".to_string(),
            remediation: Some(
                "reference this secret from a provider or remove it manually".to_string(),
            ),
        })
        .collect()
}

/// OAuth seat-pool section: one finding per `[pools.<name>]` block, then one
/// per `oauth://` reference on a provider entry NO pool claims.
///
/// A pool is the unit an operator reasons about, so the pool line names its
/// members and their seats, its `seat_selection`, whether it accepts new
/// logins, and any member the credential store holds no seat for. A pool
/// missing a member's credential is a `Warn` naming the member; a pool no
/// member of which has a stored credential is a `Fail` -- every model naming
/// it is refused locally until one member has a credential. Standalone ref rows stay purely informational `Pass`
/// findings with no remediation.
///
/// LIMIT, deliberate: this section runs on a doctor pass that builds NO
/// router, so the presence answers come from the config plus the read-only
/// store snapshot. A member whose credential IS stored but which the factory
/// could not compile into a dispatch seat (a refused refresh, a provider block
/// the factory rejects) is only observable at BUILD time -- the router retains
/// that report for a surface that has a built router. This section therefore
/// under-reports degradation rather than guessing at it, and never claims a
/// pool is healthy in build terms.
///
/// The join and wording come from the shared
/// [`crate::commands::seat_report`] module, so this section and `config check`
/// tell one story from one state. It is derived here from `ctx.seats` keys plus
/// `ctx.config`; no extra gathering plumbing exists for it. When the credential
/// store failed to open, the snapshot is `None` (unknown presence, strategy
/// still rendered, no Warn or Fail claimed) -- the auth section keeps sole
/// ownership of the store `Fail`.
pub(super) fn section_seat_pools(ctx: &DoctorContext) -> Vec<Finding> {
    let stored: Vec<String> = ctx.seats.iter().map(|(key, _)| key.clone()).collect();
    let snapshot = if ctx.auth_store_error.is_some() {
        None
    } else {
        Some(stored.as_slice())
    };
    let mut findings: Vec<Finding> = pool_rows(&ctx.config, snapshot)
        .iter()
        .map(pool_finding)
        .collect();
    findings.extend(
        stored_seat_pool_rows(&ctx.config, snapshot)
            .iter()
            .filter(|row| row.pool.is_none())
            .map(|row| Finding {
                section: POOLS_SECTION,
                name: row.entry.clone(),
                status: Status::Pass,
                detail: describe_row(row),
                remediation: None,
            }),
    );
    findings
}

/// One pool's finding: the shared pool sentence, with the status and the
/// remediation drawn from what the config plus the store snapshot can see.
fn pool_finding(row: &PoolRow) -> Finding {
    let (status, remediation) = match row.health {
        PoolHealth::Ready | PoolHealth::Unknown => (Status::Pass, None),
        PoolHealth::Degraded => (
            Status::Warn,
            Some(
                "log in the account each member without a stored credential names \
                 (`routectl login <provider> --label <label>`) or remove it from the pool"
                    .to_string(),
            ),
        ),
        PoolHealth::Unusable => (
            Status::Fail,
            Some(
                "log in at least one of this pool's accounts \
                 (`routectl login <provider> --label <label>`); requests to a model naming \
                 the pool are refused with `credential_unusable` until one member has a \
                 credential"
                    .to_string(),
            ),
        ),
    };
    Finding {
        section: POOLS_SECTION,
        name: row.pool.clone(),
        status,
        detail: describe_pool(row),
        remediation,
    }
}

/// Orphan-seat section: each stored OAuth seat no provider entry's
/// `oauth://` ref reaches is a Warn. Read-only and non-destructive -- a
/// stored credential is never auto-deleted or refreshed. The finding names
/// the SEAT KEY only (provider id plus the operator's own label); no token
/// material, account data, or storage path is disclosed.
///
/// The label half of the key is operator-written (`login --label`), so the key
/// and the `logout` remediation it composes are both rendered through the
/// shared log-safe helper: a label bearing a newline and an ANSI sequence would
/// otherwise forge a whole finding line in the human render, and a
/// copy-pasteable remediation is the worst place to hand one back.
///
/// A config that did not load names no seat the section can trust, so then
/// it reports nothing; the config section already reports the load error.
pub(super) fn section_seat_orphans(ctx: &DoctorContext) -> Vec<Finding> {
    if ctx.config_load_error.is_some() {
        return Vec::new();
    }
    ctx.orphan_seats
        .iter()
        .map(|seat| {
            let shown = safe(seat);
            Finding {
                section: "seats",
                name: shown.clone(),
                status: Status::Warn,
                detail: format!(
                    "seat `{shown}` has stored credentials but no provider entry uses it"
                ),
                remediation: Some(orphan_seat_remediation(seat)),
            }
        })
        .collect()
}

/// Reference the orphan seat, or remove it with the `routectl logout`
/// command that removes exactly this seat: a labelled seat needs `--label`,
/// or the bare form would remove the default seat instead and leave the
/// orphan in place. A seat with no exact printable form, or whose command
/// cannot sit inside backticks, gets no command, only the sentence saying the
/// unused seat is safe to leave. Only called when the config loaded, since
/// otherwise no seat is known to be unused.
fn orphan_seat_remediation(seat_key: &str) -> String {
    let (provider, label) = seat_key
        .split_once('#')
        .map_or((seat_key, None), |(provider, label)| {
            (provider, Some(label))
        });
    let command = RerunCommand::routectl(None)
        .word("logout")
        .value(provider)
        .option("--label", label)
        .render();
    backtick_quotable(command).map_or_else(
        || no_exact_login_sentence(provider, label, None, SeatSurface::UnusedLogout).to_string(),
        |command| {
            format!(
                "reference this seat from a provider `credential` or run `{command}` to \
                 remove it"
            )
        },
    )
}

pub(super) fn section_auth(ctx: &DoctorContext) -> Vec<Finding> {
    let mut findings = oauth_seat_findings(ctx);
    findings.extend(ctx.parked_seats.iter().map(parked_seat_finding));
    findings.extend(ctx.unusable_seats.iter().map(unusable_seat_finding));
    findings
}

/// The name of the finding about the credential store as a whole.
pub(super) const STORE_FINDING: &str = "oauth credentials";

fn oauth_seat_findings(ctx: &DoctorContext) -> Vec<Finding> {
    if let Some(err) = &ctx.auth_store_error {
        return vec![Finding {
            section: "auth",
            name: STORE_FINDING.to_string(),
            status: Status::Fail,
            detail: format!("credential store could not be opened: {}", err.class),
            remediation: Some(err.cause.advice()),
        }];
    }
    if ctx.seats.is_empty() {
        return vec![Finding {
            section: "auth",
            name: "oauth credentials".to_string(),
            status: Status::Warn,
            detail: "no oauth providers are logged in".to_string(),
            remediation: Some("run `routectl login <provider>` to authenticate".to_string()),
        }];
    }
    ctx.seats
        .iter()
        .map(|(key, rec)| {
            let surface = if ctx.config_load_error.is_some() {
                SeatSurface::ConfigUnloaded
            } else if ctx.orphan_seats.contains(key) {
                SeatSurface::Unused
            } else {
                SeatSurface::Configured
            };
            auth_finding(key, rec, ctx.now_unix, ctx.login_config.as_deref(), surface)
        })
        .collect()
}

/// One seat's auth finding. The seat key's label half is operator-written, so
/// the finding name routes through the shared log-safe helper -- same reason
/// as the orphan section -- and the `login` remediation names the seat's
/// exact command, or none when it has no exact printable form, with the
/// sentence `surface` makes true for the seat.
fn auth_finding(
    seat_key: &str,
    rec: &TokenRecord,
    now: u64,
    login_config: Option<&Path>,
    surface: SeatSurface,
) -> Finding {
    if rec.is_locally_usable(now) {
        Finding {
            section: "auth",
            name: safe(seat_key),
            status: Status::Pass,
            detail: "logged in".to_string(),
            remediation: None,
        }
    } else {
        let (provider, label) = match seat_key.split_once('#') {
            Some((provider, label)) => (provider, Some(label)),
            None => (seat_key, None),
        };
        Finding {
            section: "auth",
            name: safe(seat_key),
            status: Status::Warn,
            detail: "access token expired".to_string(),
            remediation: Some(seat_login_hint(
                seat_login_command(provider, label, login_config),
                "to renew this seat",
                no_exact_login_sentence(provider, label, login_config, surface),
            )),
        }
    }
}

/// Capability section: the config-derived findings NOT absorbed by the
/// capability matrix panel. The operator override cells and the runtime-only
/// learned line are structured cells on the matrix panel; what remains here
/// is the config-unavailable degradation line, or, for a config that loads,
/// one line when `[capability] enabled = false` switches learning off. The
/// section NEVER emits a `Fail`, so it can never flip the doctor exit code.
pub(super) fn section_capability(ctx: &DoctorContext) -> Vec<Finding> {
    match ctx.capability.panel_unavailable.as_deref() {
        Some(redacted) => vec![capability_unavailable(redacted)],
        None if !ctx.config.capability.enabled => vec![capability_learning_off()],
        None => Vec::new(),
    }
}

/// The section and name of the finding that says learning is off.
const CAPABILITY_SECTION: &str = "capability";
const LEARNING_OFF_NAME: &str = "learning";

/// Whether `findings` carry the learning-off finding.
pub(super) fn reports_learning_off(findings: &[Finding]) -> bool {
    findings
        .iter()
        .any(|f| f.section == CAPABILITY_SECTION && f.name == LEARNING_OFF_NAME)
}

fn capability_learning_off() -> Finding {
    Finding {
        section: CAPABILITY_SECTION,
        name: LEARNING_OFF_NAME.to_string(),
        status: Status::Warn,
        detail: "Learning is off. Stored entries are not used or updated. Eligible requests can \
                 still be repaired after rejection, within the per-request limit."
            .to_string(),
        remediation: Some(
            "set `[capability] enabled = true` to learn and apply capability verdicts again"
                .to_string(),
        ),
    }
}

/// The panel-unavailable finding: the config layer could not be parsed. The
/// detail carries ONLY the already-redacted load error (routed through the
/// shared parse-error redactor at gather time) -- never raw loader text.
/// `Warn`, so it degrades honestly without flipping the exit code (the
/// version section owns the config-load `Fail`).
fn capability_unavailable(redacted: &str) -> Finding {
    let detail = if redacted.trim().is_empty() {
        "capability panel unavailable: the config could not be loaded".to_string()
    } else {
        format!("capability panel unavailable: {redacted}")
    };
    Finding {
        section: CAPABILITY_SECTION,
        name: "panel".to_string(),
        status: Status::Warn,
        detail,
        remediation: Some(
            "resolve the config error reported above, then re-run `routectl doctor`".to_string(),
        ),
    }
}

/// Pricing section: one deterministic row per configured model naming each of
/// its five prices, and each other priced cache-write lifetime, with the
/// source that gave it, and the date of each price
/// table read. Purely informational -- an unpriced model is a legitimate
/// configuration -- so no row here can Fail and the section can never move
/// the exit code.
pub(super) fn section_pricing(ctx: &DoctorContext) -> Vec<Finding> {
    let Some(first) = ctx.pricing.first() else {
        return Vec::new();
    };
    std::iter::once(price_tables_finding(first.tables))
        .chain(ctx.pricing.iter().map(pricing_finding))
        .collect()
}

/// The dates of the price tables every row resolved against, said once for
/// the section: every row reads the same tables.
pub(super) fn price_tables_finding(tables: PriceTableDates) -> Finding {
    Finding {
        section: "pricing",
        name: "price tables".to_string(),
        status: Status::Pass,
        detail: render_table_dates(tables),
        remediation: None,
    }
}

/// Pure mapping of one resolved [`PricingRow`] to its finding. A priced
/// row reads its known prices as `in <rate>, out <rate>, cache read <rate>,
/// write <lifetime> <rate> / ...`, the subscription line's shape; the table
/// dates are the section's own finding.
///
/// A price table (`refreshed`, `shipped`, or `derived` from one) is the usual
/// source, so it goes unnamed; a price the model's own `[models.X.pricing]`
/// sets is the exception and is named. A dimension no source prices is named
/// with where to set it, since usage reports no cost for traffic that uses it.
///
/// Nothing from a price table is rendered beyond the prices and the table
/// dates: sources are fixed tokens, and the table provider that matched is
/// never named.
///
/// A subscription row is billed by seat; its prices are the basis of the
/// usage report's API-equivalent value, so it lists them, and when that
/// value is incomplete, which prices it lacks.
pub(super) fn pricing_finding(row: &PricingRow) -> Finding {
    let detail = if row.subscription {
        subscription_detail(row, row.sources.is_unknown())
    } else if row.sources.is_unknown() {
        unpriced_detail(row)
    } else {
        priced_detail(row)
    };
    Finding {
        section: "pricing",
        name: safe(&row.nickname),
        status: Status::Pass,
        detail,
        remediation: None,
    }
}

/// A row no source prices: the dimensions it lacks and where to set them,
/// the shape of a priced row's missing-dimension clause.
fn unpriced_detail(row: &PricingRow) -> String {
    let mut detail = missing_price_clause(row).unwrap_or_default();
    if let Some(notes) = render_write_conflicts(&row.nickname, &row.write_conflicts) {
        let _ = write!(detail, "; {notes}");
    }
    detail
}

/// `no price for <dimensions> - set in [models.<m>.pricing]`, or `None`
/// when every dimension resolves.
fn missing_price_clause(row: &PricingRow) -> Option<String> {
    let missing = missing_equivalence_dimensions(&row.pricing);
    (!missing.is_empty()).then(|| {
        format!(
            "no price for {} - set in [models.{}.pricing]",
            missing.join(", "),
            safe(&row.nickname)
        )
    })
}

/// The known prices, then the ones `[models.X.pricing]` sets when any does,
/// any double-spelled write lifetime, and the dimensions no source prices.
fn priced_detail(row: &PricingRow) -> String {
    let block = format!("[models.{}.pricing]", safe(&row.nickname));
    let known: Vec<_> = row
        .fields
        .iter()
        .filter(|(_, value, _)| value.is_some())
        .copied()
        .collect();
    let mut detail = render_api_prices(&known);
    if let Some(own) = own_priced_clause(&known) {
        let _ = write!(detail, "; {own} from {block}");
    }
    if let Some(notes) = render_write_conflicts(&row.nickname, &row.write_conflicts) {
        let _ = write!(detail, "; {notes}");
    }
    if let Some(missing) = missing_price_clause(row) {
        let _ = write!(detail, "; {missing}");
    }
    detail
}

/// Which known prices the model's own pricing block sets: `prices` when it
/// sets every one, else their names; `None` when it sets none.
fn own_priced_clause(known: &[(PriceDimension, Option<f64>, PriceSource)]) -> Option<String> {
    let own: Vec<String> = known
        .iter()
        .filter(|(_, _, source)| *source == PriceSource::ModelConfig)
        .map(|(dimension, _, _)| dimension_label(*dimension))
        .collect();
    if own.is_empty() {
        None
    } else if own.len() == known.len() {
        Some("prices".to_string())
    } else {
        Some(own.join(", "))
    }
}

/// `subscription; API prices <prices>`, then which prices the API-equivalent
/// value lacks when it lacks any. A subscription no source prices says so
/// and lists no prices.
fn subscription_detail(row: &PricingRow, unpriced: bool) -> String {
    let fix = format!("set them in [models.{}.pricing]", safe(&row.nickname));
    if unpriced {
        return format!("subscription; no API prices: no source prices this upstream; {fix}");
    }
    let mut detail = format!(
        "subscription; API prices {}",
        render_api_prices(&row.fields)
    );
    if let Some(notes) = render_write_conflicts(&row.nickname, &row.write_conflicts) {
        let _ = write!(detail, "; {notes}");
    }
    let missing = missing_equivalence_dimensions(&row.pricing);
    if !missing.is_empty() {
        let _ = write!(
            detail,
            "; usage withholds the API-equivalent value for traffic that uses unpriced \
             dimensions ({}); {fix}",
            missing.join(", ")
        );
    }
    detail
}

/// The prices as `in <rate>, out <rate>, cache read <rate>, write <lifetime>
/// <rate> / <lifetime> <rate>`, the cache writes in the order given.
fn render_api_prices(fields: &[(PriceDimension, Option<f64>, PriceSource)]) -> String {
    let mut parts = Vec::new();
    let mut writes = Vec::new();
    for (dimension, value, _) in fields {
        let rate = render_rate(*value);
        match dimension {
            PriceDimension::Input => parts.push(format!("in {rate}")),
            PriceDimension::Output => parts.push(format!("out {rate}")),
            PriceDimension::CacheRead => parts.push(format!("cache read {rate}")),
            PriceDimension::CacheWrite(seconds) => writes.push(format!(
                "{} {rate}",
                routectl_core::format_cache_lifetime(*seconds)
            )),
        }
    }
    if !writes.is_empty() {
        parts.push(format!("write {}", writes.join(" / ")));
    }
    parts.join(", ")
}

/// One note per cache-write lifetime a pricing block sets under both
/// spellings at different values, naming the value in force. `None` when
/// there is no such lifetime.
fn render_write_conflicts(
    nickname: &str,
    conflicts: &[CacheWriteSpellingConflict],
) -> Option<String> {
    if conflicts.is_empty() {
        return None;
    }
    let notes: Vec<String> = conflicts
        .iter()
        .map(|conflict| {
            format!(
                "[models.{}.pricing] prices the {} cache write twice: {} {} is used and \
                 cache_write_per_mtok.{} {} is ignored (the legacy key wins)",
                safe(nickname),
                routectl_core::format_cache_lifetime(conflict.seconds),
                conflict.legacy_key,
                render_rate(Some(conflict.legacy_rate)),
                safe(&conflict.map_key),
                render_rate(Some(conflict.map_rate)),
            )
        })
        .collect();
    Some(notes.join("; "))
}

/// The date of each price table layer, or `none` for an absent layer; the
/// finding's name says they are the price tables.
fn render_table_dates(tables: PriceTableDates) -> String {
    let date = |d: Option<TableDate>| d.map_or_else(|| "none".to_string(), |d| d.to_string());
    format!(
        "refreshed {}, shipped {}",
        date(tables.refreshed),
        date(tables.shipped)
    )
}

/// One per-million price as money: at least two decimals, up to four so a
/// sub-cent price is not rounded away, or `unknown` when no source gives it.
fn render_rate(per_mtok: Option<f64>) -> String {
    per_mtok.map_or_else(
        || "unknown".to_string(),
        |v| {
            let four = format!("{v:.4}");
            let trimmed = four.trim_end_matches('0');
            let decimals = trimmed.split_once('.').map_or(0, |(_, d)| d.len());
            if decimals < 2 {
                format!("${v:.2}")
            } else {
                format!("${trimmed}")
            }
        },
    )
}

/// Knobs section: one deterministic row per configured model naming where its
/// outbound `max_output_tokens` ceiling comes from and what it resolves to.
/// Purely informational -- every state is a legitimate configuration -- so no
/// row here can Fail and the section can never move the exit code.
pub(super) fn section_knobs(ctx: &DoctorContext) -> Vec<Finding> {
    ctx.knobs.iter().map(knob_finding).collect()
}

/// Pure mapping of one resolved [`KnobRow`] to its finding. A default fill
/// and an egress with no fill read as one short sentence, the same for every
/// model they share, so a list grouped by sentence says each once. A
/// configured or learned value leads with `max_output_tokens <value>
/// (<source>)`, the source a [`FillSource`] token, then names the model's
/// kind and upstream.
fn knob_finding(row: &KnobRow) -> Finding {
    let selector = format!(
        "kind {} upstream {}",
        safe(&row.provider_kind),
        safe(&row.upstream)
    );
    let detail = match row.fill {
        None => match row.configured {
            None => "no default limit".to_string(),
            Some(tokens) => {
                let uses = if row.provider_kind == routectl_core::provider_kind::config::BEDROCK {
                    "the window-gate reserve and the limit Converse sends with legacy thinking"
                } else {
                    "the window-gate reserve"
                };
                format!(
                    "max_output_tokens {tokens} (model-config) -- {selector}; the egress \
                     forwards an omitted limit as omitted; this value sizes {uses}"
                )
            }
        },
        Some(fill) if fill.source == FillSource::Default => format!(
            "sends {} when the client sets no limit; set max_output_tokens on a model whose \
             ceiling is lower",
            fill.tokens
        ),
        Some(fill) => {
            let lead = format!(
                "max_output_tokens {} ({})",
                fill.tokens,
                fill.source.as_str()
            );
            let tail = match row.lowers {
                _ if fill.source == FillSource::ModelConfig => {
                    "a ceiling learned from an upstream refusal can lower it".to_string()
                }
                lowers => format!(
                    "learned from an upstream refusal, it lowers {} until it decays",
                    lowers.map_or_else(|| "the fill".to_string(), |base| base.to_string())
                ),
            };
            format!("{lead} -- {selector}; {tail}")
        }
    };
    Finding {
        section: "knobs",
        name: safe(&row.nickname),
        status: Status::Pass,
        detail,
        remediation: None,
    }
}

/// Tuning section: one row per resolved-tuning target naming each breaker,
/// RPM and timeout cell its own model, provider or pool tier sets, as
/// `key=value (source)`; a value the `[retry]` table or the shipped default
/// supplies applies to every target alike and is left to
/// `config show --effective`. Purely informational: every row is a Pass with
/// no remediation, so the section never moves the exit code.
pub(super) fn section_tuning(ctx: &DoctorContext) -> Vec<Finding> {
    ctx.tuning.iter().map(tuning_finding).collect()
}

fn tuning_finding(row: &TuningRow) -> Finding {
    Finding {
        section: "tuning",
        name: format!("{} {}", tuning_kind(row.kind), safe(&row.target)),
        status: Status::Pass,
        detail: tuning_detail(&row.tuning),
        remediation: None,
    }
}

/// The target's own settings, or the sentence every target with none shares.
fn tuning_detail(tuning: &routectl_router::ResolvedTuning) -> String {
    let own = tuning_overrides(tuning);
    if own.is_empty() {
        "no tuning of its own".to_string()
    } else {
        own.join(", ")
    }
}
