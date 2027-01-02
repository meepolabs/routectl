//! Items for models that could not load: each cause's words and fix, the
//! fold over several models, and the refresh failure such an item names.

use routectl_auth::RenewalFailureReason;
use routectl_router::{Billing, Finding, Status};
use serde_json::json;

use super::super::{
    AccountSnapshot, AttentionInputs, AttentionItem, AttentionKind, CredentialState, PoolSnapshot,
    RouteSnapshot, Severity, VerdictSeverity, ViewTarget, active_items, active_items_with_subsumed,
    build,
};
use super::*;
use crate::commands::doctor::daemon_attention::{DaemonAttention, parse, render};

const NOW: i64 = 1_800_000_000_000;
const MIN: i64 = 60_000;
const ENTRY: &str = "codex-one";
const LOGIN: &str = "codex#work";
const LOGIN_COMMAND: &str = "routectl login codex --label work";

fn login(provider: &str, label: Option<&str>) -> (String, Option<String>) {
    (provider.to_string(), label.map(str::to_string))
}

fn not_stored(label: Option<&str>) -> LoadFailureCause {
    let (provider, label) = login("codex", label);
    LoadFailureCause::LoginNotStored { provider, label }
}

fn no_account_id(label: Option<&str>) -> LoadFailureCause {
    let (provider, label) = login("codex", label);
    LoadFailureCause::NoAccountId { provider, label }
}

/// `model` on `entry`, whose credential is the `codex#work` login.
fn failed_on(entry: &str, model: &str, cause: LoadFailureCause) -> LoadFailureSnapshot {
    let (provider, label) = login("codex", Some("work"));
    LoadFailureSnapshot {
        failure: ModelLoadFailure {
            model: model.to_string(),
            provider_entry: entry.to_string(),
            cause,
        },
        account: Some(LOGIN.to_string()),
        entry_fix: SeatFix::Login { provider, label },
        unreadable_file: None,
    }
}

fn failed(model: &str, cause: LoadFailureCause) -> LoadFailureSnapshot {
    failed_on(ENTRY, model, cause)
}

fn with_failures(load_failures: Vec<LoadFailureSnapshot>) -> AttentionInputs {
    AttentionInputs {
        now_ms: NOW,
        load_failures,
        ..AttentionInputs::default()
    }
}

/// An account with nothing listed against it.
fn quiet_account(account: &str) -> AccountSnapshot {
    AccountSnapshot {
        account: account.to_string(),
        display: format!("display of {account}"),
        credential: CredentialState::Usable,
        fix: Some(LOGIN_COMMAND.to_string()),
        remediation: None,
        refresh_failure: None,
        poll_failure: None,
        windows: Vec::new(),
        billing: Billing::Unknown,
        billing_fresh: false,
    }
}

/// A usable account whose token refresh has failed for four minutes.
fn refresh_failing(account: &str) -> AccountSnapshot {
    AccountSnapshot {
        refresh_failure: Some(RefreshFailure {
            since_ms: NOW - 4 * MIN,
            reason: RenewalFailureReason::Network,
            is_retried: true,
        }),
        ..quiet_account(account)
    }
}

fn doctor_failure() -> Finding {
    Finding {
        section: "auth",
        name: "oauth credentials".to_string(),
        status: Status::Fail,
        detail: "credential store could not be opened".to_string(),
        remediation: None,
    }
}

fn loaded_route(account: &str) -> RouteSnapshot {
    RouteSnapshot {
        state_key: "m-loaded".to_string(),
        provider_entry: "codex-two".to_string(),
        account: Some(account.to_string()),
        last_outcome: None,
        circuit_open: false,
        retrying: false,
        open_since_ms: None,
    }
}

fn keys_of(items: &[AttentionItem]) -> Vec<&str> {
    items.iter().map(|item| item.key.as_str()).collect()
}

#[test]
fn each_cause_carries_its_reason_token_and_fix() {
    let restart = "set the variable where routectl runs, then restart routectl";
    let rows = [
        (
            not_stored(Some("work")),
            "this login is not stored",
            "login_not_stored",
            Some(LOGIN_COMMAND),
            None,
        ),
        (
            not_stored(None),
            "this login is not stored",
            "login_not_stored",
            Some("routectl login codex"),
            None,
        ),
        (
            no_account_id(Some("work")),
            "no ChatGPT account id is recorded for this login",
            "no_account_id",
            Some(LOGIN_COMMAND),
            None,
        ),
        (
            LoadFailureCause::LoginsUnreadable,
            "the file with the stored logins could not be read",
            "logins_unreadable",
            None,
            Some(
                "repair credentials.json; if you remove it instead, every stored login is gone and \
                 each needs a new `routectl login`",
            ),
        ),
        (
            LoadFailureCause::EnvNotSet {
                name: Some("RELAY_KEY".to_string()),
            },
            "env var RELAY_KEY not set",
            "env_not_set",
            None,
            Some(restart),
        ),
        (
            LoadFailureCause::EnvNotSet { name: None },
            "env var not set",
            "env_not_set",
            None,
            Some(restart),
        ),
        (
            LoadFailureCause::SecretFileUnreadable,
            "the secret file could not be read",
            "secret_file_unreadable",
            None,
            Some(
                "provide a readable file:// credential for provider entry `codex-one`, then \
                 reload the config",
            ),
        ),
        (
            LoadFailureCause::Other,
            "routectl's log says why",
            "other",
            None,
            Some("correct provider entry `codex-one`, then reload the config"),
        ),
    ];

    for (cause, reason, token, fix, remediation) in rows {
        let name = format!("{cause:?}");
        let items = active_items(&with_failures(vec![failed("m-codex", cause)]));

        assert_eq!(items.len(), 1, "{name}: {items:?}");
        let item = &items[0];
        assert_eq!(item.subject, "m-codex", "{name}");
        assert_eq!(item.cause, format!("Failed to load: {reason}"), "{name}");
        assert_eq!(item.raw_token, format!("model_not_loaded ({token})"));
        assert_eq!(item.fix.as_deref(), fix, "{name}");
        assert_eq!(item.remediation.as_deref(), remediation, "{name}");
        assert_eq!(item.targets, Some(vec!["m-codex".to_string()]), "{name}");
    }
}

/// The fix for AWS credentials names the source the entry is configured
/// with, never one guessed from the cause.
#[test]
fn unavailable_aws_credentials_name_the_entrys_own_source() {
    let snapshot = LoadFailureSnapshot {
        account: Some("#bed".to_string()),
        entry_fix: SeatFix::Credential {
            entry: "bed".to_string(),
            scheme: Some("aws://chain"),
        },
        ..failed_on("bed", "nova", LoadFailureCause::AwsCredentialsUnavailable)
    };

    let items = active_items(&with_failures(vec![snapshot]));

    assert_eq!(
        items[0].cause,
        "Failed to load: aws credentials unavailable"
    );
    assert_eq!(items[0].fix, None);
    assert_eq!(
        items[0].remediation.as_deref(),
        Some(
            "provide a readable aws://chain credential for provider entry `bed`, then reload the \
             config"
        )
    );
}

/// An `account_id_ref` can name another login than the entry's credential:
/// the fix logs that one in, while the item stays on the entry's own
/// account, the one the Accounts view lists.
#[test]
fn a_cause_on_another_login_is_fixed_by_that_login() {
    let items = active_items(&with_failures(vec![failed(
        "m-codex",
        no_account_id(Some("other")),
    )]));

    assert_eq!(items[0].account.as_deref(), Some(LOGIN));
    assert_eq!(
        items[0].fix.as_deref(),
        Some("routectl login codex --label other")
    );
}

/// One unloaded model is a degraded item that moves the verdict; it ranks
/// behind an empty pool and ahead of every account item.
#[test]
fn an_unloaded_model_moves_the_verdict_and_ranks_with_the_broken_routes() {
    let alone = AttentionInputs {
        accounts: vec![quiet_account(LOGIN)],
        ..with_failures(vec![failed("m-codex", not_stored(Some("work")))])
    };
    let among = AttentionInputs {
        pools: vec![PoolSnapshot {
            pool: "seats".to_string(),
            configured: 1,
            eligible: 0,
        }],
        accounts: vec![quiet_account(LOGIN), refresh_failing("anthropic#a")],
        ..alone.clone()
    };

    let attention = build(&alone);
    let ranked: Vec<AttentionKind> = build(&among).items.iter().map(|item| item.kind).collect();

    assert_eq!(attention.verdict.severity, VerdictSeverity::Degraded);
    assert_eq!(
        attention.verdict.text,
        "m-codex: Failed to load: this login is not stored"
    );
    assert_eq!(attention.verdict.target, Some(ViewTarget::Accounts));
    assert_eq!(attention.items[0].severity, Severity::Degraded);
    assert_eq!(attention.counts.degraded, 1);
    assert_eq!(
        ranked,
        [
            AttentionKind::PoolEmpty,
            AttentionKind::ModelNotLoaded,
            AttentionKind::AccountRefreshFailing,
        ]
    );
}

#[test]
fn several_models_on_one_entry_are_one_item_naming_at_most_three() {
    let rows: [(&[&str], &str); 4] = [
        (
            &["b", "a"],
            "2 models failed to load: env var K not set (a, b)",
        ),
        (
            &["c", "b", "a"],
            "3 models failed to load: env var K not set (a, b, c)",
        ),
        (
            &["d", "c", "b", "a"],
            "4 models failed to load: env var K not set (a, b, c and 1 more)",
        ),
        (
            &["e", "d", "c", "b", "a"],
            "5 models failed to load: env var K not set (a, b, c and 2 more)",
        ),
    ];

    for (models, cause) in rows {
        let unset = || LoadFailureCause::EnvNotSet {
            name: Some("K".to_string()),
        };
        let failures = models.iter().map(|model| failed(model, unset())).collect();

        let items = active_items(&with_failures(failures));

        assert_eq!(items.len(), 1, "{cause}: {items:?}");
        assert_eq!(items[0].subject, ENTRY, "{cause}");
        assert_eq!(items[0].cause, cause);
        let mut sorted: Vec<String> = models.iter().map(ToString::to_string).collect();
        sorted.sort();
        assert_eq!(items[0].targets, Some(sorted), "{cause}");
    }
}

/// An item links to Accounts only while Accounts shows its account as failed
/// to load: the account is configured and no model on it loaded.
#[test]
fn an_item_links_to_accounts_only_while_no_model_on_its_account_loaded() {
    let on = |entry: &str, account: Option<&str>| LoadFailureSnapshot {
        account: account.map(str::to_string),
        ..failed_on(entry, "m-codex", not_stored(Some("work")))
    };
    let accounts = Some(ViewTarget::Accounts);
    let rows = [
        (
            "no model on the login loaded",
            vec![on(ENTRY, Some(LOGIN))],
            vec![LOGIN],
            vec![],
            vec![accounts],
        ),
        (
            "a model on another login loaded",
            vec![on(ENTRY, Some(LOGIN))],
            vec![LOGIN, "xai"],
            vec![loaded_route("xai")],
            vec![accounts],
        ),
        (
            "another model on the login loaded",
            vec![on(ENTRY, Some(LOGIN))],
            vec![LOGIN],
            vec![loaded_route(LOGIN)],
            vec![None],
        ),
        (
            "Accounts lists no such account",
            vec![on(ENTRY, Some(LOGIN))],
            vec!["xai"],
            vec![],
            vec![None],
        ),
        (
            "the item is about no account",
            vec![on(ENTRY, None)],
            vec![LOGIN],
            vec![],
            vec![None],
        ),
        (
            "two entries, a model on the first one's login loaded",
            vec![on(ENTRY, Some(LOGIN)), on("grok", Some("xai"))],
            vec![LOGIN, "xai"],
            vec![loaded_route(LOGIN)],
            vec![None, accounts],
        ),
    ];

    for (name, failures, configured, routes, expected) in rows {
        let attention = build(&AttentionInputs {
            accounts: configured.into_iter().map(quiet_account).collect(),
            routes,
            ..with_failures(failures)
        });

        let targets: Vec<Option<ViewTarget>> =
            attention.items.iter().map(|item| item.target).collect();
        assert_eq!(targets, expected, "{name}");
        assert_eq!(attention.verdict.target, expected[0], "{name}");
    }
}

/// The top line counts several failed models without their names, which the
/// item's own cause lists; one failed model is the subject.
#[test]
fn the_verdict_counts_several_failed_models_without_naming_them() {
    let rows: [(&[&str], &str, &str); 4] = [
        (
            &["a"],
            "a: Failed to load: this login is not stored",
            "Failed to load: this login is not stored",
        ),
        (
            &["a", "b"],
            "codex-one: 2 models failed to load (this login is not stored)",
            "2 models failed to load: this login is not stored (a, b)",
        ),
        (
            &["a", "b", "c"],
            "codex-one: 3 models failed to load (this login is not stored)",
            "3 models failed to load: this login is not stored (a, b, c)",
        ),
        (
            &["a", "b", "c", "d"],
            "codex-one: 4 models failed to load (this login is not stored)",
            "4 models failed to load: this login is not stored (a, b, c and 1 more)",
        ),
    ];
    let others = [
        ("alone", vec![], vec![], ""),
        (
            "beside another item",
            vec![refresh_failing("anthropic#a")],
            vec![],
            ", and 1 more",
        ),
        (
            "beside a doctor failure",
            vec![],
            vec![doctor_failure()],
            "; 1 other item needs attention",
        ),
        (
            "beside both",
            vec![refresh_failing("anthropic#a")],
            vec![doctor_failure()],
            ", and 1 more; 1 other item needs attention",
        ),
    ];

    for (models, line, cause) in rows {
        for (name, accounts, doctor_findings, rest) in others.clone() {
            let failures = models
                .iter()
                .map(|model| failed(model, not_stored(Some("work"))))
                .collect();

            let attention = build(&AttentionInputs {
                accounts,
                doctor_findings,
                ..with_failures(failures)
            });

            assert_eq!(attention.verdict.text, format!("{line}{rest}"), "{name}");
            assert_eq!(attention.items[0].cause, cause, "{name}");
        }
    }
}

/// The words the verdict takes from an item stay off the wire.
#[test]
fn an_item_over_several_models_serializes_the_documented_keys_alone() {
    let failures = ["a", "b"]
        .map(|model| failed(model, not_stored(Some("work"))))
        .to_vec();

    let items = active_items(&with_failures(failures));

    let served = serde_json::to_value(&items[0]).expect("the item serializes");
    let mut keys: Vec<&str> = served
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "account",
            "cause",
            "fix",
            "key",
            "kind",
            "raw_token",
            "recovered_at_ms",
            "remediation",
            "severity",
            "since_ms",
            "state",
            "subject",
            "target",
            "targets",
            "until_ms",
        ]
    );
}

/// A login file that cannot be read keeps two entries on two logins from
/// loading: one item each, beside the doctor's own item about the file.
#[test]
fn two_entries_with_one_cause_stay_two_items_beside_the_doctor_failure() {
    let unreadable = |entry: &str, model: &str, account: &str| LoadFailureSnapshot {
        account: Some(account.to_string()),
        ..failed_on(entry, model, LoadFailureCause::LoginsUnreadable)
    };
    let inputs = AttentionInputs {
        doctor_findings: vec![doctor_failure()],
        ..with_failures(vec![
            unreadable("codex-one", "m-codex", "codex#work"),
            unreadable("grok", "m-grok", "xai"),
        ])
    };

    let items = active_items(&inputs);

    assert_eq!(
        keys_of(&items),
        [
            "model_not_loaded:codex-one/logins_unreadable",
            "model_not_loaded:grok/logins_unreadable",
            "doctor_failure:auth/oauth credentials",
        ]
    );
    assert_eq!(items[0].subject, "m-codex");
    assert_eq!(items[1].subject, "m-grok");
}

/// A refresh failing on a login is named by the item only when that login is
/// why the model did not load and no other model on it loaded.
#[test]
fn a_failing_refresh_folds_only_into_the_item_that_names_its_login() {
    let refresh_key = format!("account_refresh_failing:{LOGIN}");
    let with_refresh_on = |account: &str, cause, routes| AttentionInputs {
        accounts: vec![refresh_failing(account)],
        routes,
        ..with_failures(vec![failed("m-codex", cause)])
    };
    let unset = LoadFailureCause::EnvNotSet {
        name: Some("ACCOUNT_ID".to_string()),
    };
    let rows = [
        (
            "login not stored",
            with_refresh_on(LOGIN, not_stored(Some("work")), Vec::new()),
            "model_not_loaded (login_not_stored); refresh_failing (network)",
            Vec::new(),
            vec![refresh_key.clone()],
        ),
        (
            "logins unreadable",
            with_refresh_on(LOGIN, LoadFailureCause::LoginsUnreadable, Vec::new()),
            "model_not_loaded (logins_unreadable); refresh_failing (network)",
            Vec::new(),
            vec![refresh_key.clone()],
        ),
        (
            "another model on the login loaded",
            with_refresh_on(
                LOGIN,
                no_account_id(Some("work")),
                vec![loaded_route(LOGIN)],
            ),
            "model_not_loaded (no_account_id)",
            vec![refresh_key.clone()],
            Vec::new(),
        ),
        (
            "a model on another login loaded",
            with_refresh_on(
                LOGIN,
                no_account_id(Some("work")),
                vec![loaded_route("xai")],
            ),
            "model_not_loaded (no_account_id); refresh_failing (network)",
            Vec::new(),
            vec![refresh_key.clone()],
        ),
        (
            "the cause is a variable, not the login",
            with_refresh_on(LOGIN, unset, Vec::new()),
            "model_not_loaded (env_not_set)",
            vec![refresh_key],
            Vec::new(),
        ),
        (
            "the refresh fails on another login",
            with_refresh_on("codex", not_stored(Some("work")), Vec::new()),
            "model_not_loaded (login_not_stored)",
            vec!["account_refresh_failing:codex".to_string()],
            Vec::new(),
        ),
    ];

    for (name, inputs, raw_token, beside, subsumed) in rows {
        let built = active_items_with_subsumed(&inputs);

        assert_eq!(built.items[0].raw_token, raw_token, "{name}");
        assert_eq!(keys_of(&built.items[1..]), beside, "{name}");
        assert_eq!(
            built.subsumed.into_iter().collect::<Vec<_>>(),
            subsumed,
            "{name}"
        );
    }
}

/// Names are config text: the list carries them as written, the terminal
/// reader drops what could drive a terminal, a sentence never lets one close
/// its backticks, and a label with no exact form gets no command.
#[test]
fn hostile_names_reach_the_terminal_without_controls_or_a_command() {
    let hostile = "m\u{1b}[2Jx\nfix: rm";
    let failures = vec![
        failed(hostile, not_stored(Some("wo\u{200b}rk"))),
        failed_on("re`lay", "m-other", LoadFailureCause::Other),
    ];

    let items = active_items(&with_failures(failures.clone()));
    let lines = terminal_lines(&with_failures(failures));

    assert_eq!(items[0].subject, hostile);
    assert_eq!(items[0].fix, None);
    assert_eq!(
        items[0].remediation.as_deref(),
        Some(crate::commands::rerun::NO_EXACT_LOGIN_COMMAND)
    );
    assert_eq!(
        items[1].remediation.as_deref(),
        Some("correct provider entry `re?lay`, then reload the config")
    );
    assert!(lines.iter().any(|line| line.contains("rm: Failed to load")));
    assert!(
        lines.iter().all(|line| !line.contains(char::is_control)),
        "{lines:#?}"
    );
}

/// The lines `routectl doctor` prints for the list over `inputs`.
fn terminal_lines(inputs: &AttentionInputs) -> Vec<String> {
    let attention = build(inputs);
    let body = json!({
        "schema_version": 1,
        "as_of": "2027-01-15T08:00:00Z",
        "data": {
            "verdict": attention.verdict,
            "counts": attention.counts,
            "coverage": { "doctor": "current" },
            "items": attention.items,
        },
    });
    let parsed = parse(body.to_string().as_bytes()).expect("the list reads");
    render(&DaemonAttention {
        address: "http://127.0.0.1:1/status/attention".to_string(),
        schema_version: parsed.schema_version,
        as_of: parsed.as_of,
        data: parsed.data,
        list: parsed.list,
    })
}

/// `routectl doctor`'s reader shows an item over four long names whole, and
/// takes a label that needs quoting as a login command.
#[test]
fn the_terminal_reader_shows_the_item_uncut_with_its_fix_as_a_command() {
    let long = |n: usize| format!("{}-{n}", "m".repeat(58));
    let failures = (1..=4)
        .map(|n| failed(&long(n), no_account_id(Some("my seat"))))
        .collect();

    let lines = terminal_lines(&with_failures(failures));

    let shown = format!(
        "  degraded model_not_loaded: codex-one: 4 models failed to load: no ChatGPT account id \
         is recorded for this login ({}, {}, {} and 1 more)",
        long(1),
        long(2),
        long(3)
    );
    assert!(lines.contains(&shown), "{lines:#?}");
    assert!(
        lines.contains(&"      fix: routectl login codex --label 'my seat'".to_string()),
        "{lines:#?}"
    );
}
