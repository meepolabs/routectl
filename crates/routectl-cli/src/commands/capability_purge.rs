//! `routectl capability purge <lane> <capability>` -- ask the running daemon
//! to drop one learned-capability entry.
//!
//! The lane is the learned identity exactly as doctor prints it:
//! `provider_entry#upstream`, the `[providers]` entry that egresses the
//! request and the upstream model id it sends. It is parsed through the
//! router's single lane parser before anything leaves this process, so a
//! target spelled any other way (a bare nickname, say) is refused here with a
//! message rather than reported by the daemon as "nothing to purge".
//!
//! # Why this goes through the daemon
//!
//! A learned negative lives in the daemon's in-memory registry, and its
//! persisted form lives in a SQLite ledger the daemon holds open. So this
//! command NEVER touches the ledger: editing the file directly would leave the
//! live verdict steering routing until the next restart, and a read-write open
//! against the daemon's own database is how a healthy ledger loses its
//! write-ahead sidecars. The daemon owns the state; this command is a client.
//!
//! # Persistence is the override config, not this command
//!
//! A purge removes ONE observation. Traffic that provokes the same rejection
//! teaches it again, which is correct -- an observation is not a decision. An
//! operator who wants the decision to stick writes it in
//! `[capability.overrides]` (see CONFIGURATION.md, "Capability intelligence"),
//! and this command points them there rather than offering a second, competing
//! runtime store for the same intent.

use routectl_router::Config;
use serde_json::json;

use super::daemon_client::{self, REQUEST_TIMEOUT};

/// Path of the daemon's purge route.
const PURGE_PATH: &str = "/control/capability/purge";

/// Where an operator sets a DURABLE decision, quoted verbatim in the success
/// output. One spelling, so the command and the docs cannot drift on the name.
const OVERRIDE_TABLE: &str = "[capability.overrides]";

/// Ceiling on the rendered refusal code. A real code is a short closed-set
/// token; the cap only bounds what an impostor on that port can push into the
/// operator's terminal through a diagnostic line.
const MAX_REFUSAL_CODE_CHARS: usize = 64;

/// Run one purge against the configured daemon and return the process exit
/// code: `0` on a purge or a clean no-op, non-zero for a `lane` that does not
/// parse (refused before any network I/O) and on any failure to reach or be
/// understood by the daemon.
///
/// Every failure path writes to stderr and returns non-zero WITHOUT touching
/// local state -- there is no local state to leave half-written, which is the
/// point of routing through the daemon. A failure is never reported as a purge.
pub async fn run(config: &Config, lane: &str, capability: &str) -> i32 {
    let Some(parsed) = routectl_router::StateKey::parse(lane) else {
        eprintln!(
            "error: `{}` is not a learned lane",
            routectl_core::sanitize_for_log(lane)
        );
        eprintln!(
            "       a lane is `<provider>#<upstream>`: the `[providers]` entry and the \
             upstream model id, exactly as `routectl doctor` prints it"
        );
        return 1;
    };
    // Derive the destination BEFORE resolving any credential: an underivable
    // one must refuse locally rather than put a listener token on a socket
    // whose address nobody chose.
    let Some(url) = daemon_client::control_url(&config.server.host, config.server.port, PURGE_PATH)
    else {
        eprintln!(
            "error: could not derive a loopback control address from the \
             configured `[server] host`"
        );
        eprintln!(
            "       the control surface is loopback-only; `[server] host` must \
             be an explicit loopback literal (`127.0.0.1` or `::1`) or a \
             wildcard bind (`0.0.0.0` or `::`)"
        );
        eprintln!(
            "       a hostname -- `localhost` included -- is not accepted: it \
             names no address family, and resolving it would let a resolver \
             decide where this request goes"
        );
        return 1;
    };
    let client = match daemon_client::build_client(REQUEST_TIMEOUT) {
        Ok(client) => client,
        Err(e) => {
            eprintln!("error: could not build an HTTP client: {e}");
            return 1;
        }
    };

    let mut request = client.post(&url).json(&json!({
        "state_key": parsed.as_lane_key(),
        "capability_key": capability,
    }));
    // The daemon's control route sits behind the SAME listener auth as
    // `/v1/*`, so a token-configured daemon needs a credential here. Only the
    // first configured token is sent: the set is an accept-list, so any member
    // authenticates, and sending more than one would leak how many are
    // configured. The value is a secret REFERENCE in config; resolving it is
    // the caller's business, not this command's -- so an unresolvable
    // reference simply produces an unauthenticated request and the daemon's own
    // 401 is what the operator sees.
    if let Some(token) = daemon_client::first_listener_token(config).await {
        request = request.header("x-api-key", token);
    }

    let response = match request.send().await {
        Ok(response) => response,
        Err(e) => {
            eprintln!("error: could not reach the routectl daemon at {url}: {e}");
            eprintln!("       is `routectl serve` running on that address?");
            return 1;
        }
    };

    let status = response.status();
    // A 3xx arm ahead of the success gate, for the DIAGNOSTIC only. The
    // classification is already correct without it -- `is_success()` is
    // 200..300, so a 3xx takes the failure path either way, and that is the
    // property the status test pins (it drives 3xx responses carrying a valid
    // purge-success body, which the defective `>= 400` shape would report as a
    // purge). What this arm adds is the right message: a redirect means
    // something other than the daemon answered on that port, and telling the
    // operator that beats rendering an absent `error.code` as `unknown`.
    if status.is_redirection() {
        eprintln!("error: the control address answered with a redirect (status {status})");
        eprintln!("       redirects are not followed; is another service on that port?");
        return 1;
    }
    // An unreadable, oversized or non-JSON body reads as `Null`: a refusal
    // then renders code `unknown`, and a success status has no verdict.
    let body: serde_json::Value = daemon_client::read_capped_body(response)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(serde_json::Value::Null);
    if !status.is_success() {
        // The daemon's refusal codes are a closed set, so the code is the only
        // actionable detail there is -- but this string arrives from whatever
        // answered on that port, so it is untrusted bytes on a path straight to
        // a terminal and is sanitized and capped before it is rendered. The
        // message is NOT echoed at all: it is fixed prose the daemon owns, and
        // reprinting it would make this command's output depend on the daemon's
        // wording as well as widen the untrusted surface.
        let raw_code = body["error"]["code"].as_str().unwrap_or("unknown");
        let code = render_refusal_code(raw_code);
        eprintln!("error: the daemon refused the purge (status {status}, code {code})");
        // One actionable line for the outcomes an operator can DO something
        // about, matched on the raw token before sanitization (the sanitized
        // form is for display only). Every other code, and any code this build
        // does not know, falls through with the line above alone -- guessing at
        // an unknown refusal would be worse than saying nothing.
        //
        // None of the refusals below removed anything, which is what makes
        // retrying safe and worth telling the operator.
        match raw_code {
            DURABILITY_FAILED_CODE => {
                eprintln!(
                    "       the clear could not be persisted, so this purge removed nothing."
                );
                eprintln!(
                    "       check the daemon's usage-database health, then run this again if still \
                     needed."
                );
            }
            PURGE_BUSY_CODE => {
                eprintln!(
                    "       the entry is held by another purge, an unsettled re-probe, or a \
                     reload in progress; nothing was changed."
                );
                eprintln!("       wait a moment, then run this again if still needed.");
            }
            PURGE_SUPERSEDED_CODE => {
                eprintln!(
                    "       the entry, or the address of its provider, changed while this ran, \
                     so this purge removed nothing."
                );
                eprintln!("       check the current state, then run this again if still needed.");
            }
            PURGE_STALE_CODE => {
                eprintln!(
                    "       the daemon reloaded its configuration while this ran; nothing was \
                     changed."
                );
                eprintln!("       run this again to act on the reloaded configuration.");
            }
            _ => {}
        }
        return 1;
    }

    let Some(lines) = success_lines(&body, capability, &parsed.for_log()) else {
        // A success status with no `purged` field means the daemon answered
        // something this build does not understand -- report it rather than
        // guessing, so an operator never reads a purge that may not have
        // happened.
        eprintln!("error: the daemon returned an unrecognized purge response");
        return 1;
    };
    for line in lines {
        println!("{line}");
    }
    0
}

/// The lines a success envelope renders, or `None` when it carries no
/// `purged` verdict. A seed lift is told apart from a learned purge because
/// the two leave different things behind: a lifted seed stays lifted until the
/// upstream rejects the flag again on that lane, or the lane's provider entry
/// is removed or changes kind, while a purged observation leaves no entry
/// until live traffic teaches it again.
fn success_lines(body: &serde_json::Value, capability: &str, lane: &str) -> Option<Vec<String>> {
    let purged = body["purged"].as_bool()?;
    let lines = if !purged {
        vec![format!(
            "nothing to purge: no learned entry for `{capability}` on `{lane}`"
        )]
    } else if body["seed_lifted"].as_bool() == Some(true) {
        vec![
            format!(
                "lifted the shipped seed for `{capability}` on `{lane}`: the flag is sent again"
            ),
            format!(
                "note: the lift lasts until the upstream rejects the flag again on this \
                 lane, or the lane's provider entry is removed or changes kind. To make the \
                 decision durable, set it under {OVERRIDE_TABLE} in your config."
            ),
        ]
    } else {
        vec![
            format!("purged learned capability `{capability}` on `{lane}`"),
            format!(
                "note: live traffic can teach this again. To make the decision \
                 durable, set it under {OVERRIDE_TABLE} in your config."
            ),
        ]
    };
    Some(lines)
}

/// The daemon refusal codes this command renders guidance for.
///
/// Mirrored rather than imported so the CLI keeps rendering a WIRE vocabulary
/// (this command also talks to a daemon of a different build), and pinned equal
/// to the route's own constants by a test -- so the mirror cannot drift silently
/// while the guidance quietly stops matching.
const DURABILITY_FAILED_CODE: &str = "durability_failed";
const PURGE_BUSY_CODE: &str = "purge_busy";
const PURGE_STALE_CODE: &str = "purge_stale";
const PURGE_SUPERSEDED_CODE: &str = "purge_superseded";

/// Render an untrusted refusal code safe for a terminal line.
///
/// The code arrives as a JSON string from whatever answered on the control
/// port, so it is untrusted input on a path straight to the operator's screen.
/// Rendering it raw forges output: a newline fabricates a whole extra line that
/// reads as routectl's own diagnostics ("error: purged 47 entries"), and an ANSI
/// CSI sequence repaints or clears the screen. Routed through the same shared
/// filter every log surface in this workspace uses, with a tighter cap because
/// a legitimate code is a short closed-set token.
fn render_refusal_code(raw: &str) -> String {
    routectl_core::sanitize_for_log_with_cap(raw, MAX_REFUSAL_CODE_CHARS)
}

#[cfg(test)]
#[path = "capability_purge_tests.rs"]
mod tests;
