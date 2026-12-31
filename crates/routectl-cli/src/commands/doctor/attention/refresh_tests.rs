//! What each surface says about a login whose token refresh fails, and what it
//! tells the operator to do, by reason.

use routectl_auth::RenewalFailureReason::{
    self, CredentialsDamaged, CredentialsLocked, CredentialsUnreadable, Network, NotSaved, Refused,
    TokenEndpoint,
};
use routectl_core::UpstreamReason;
use routectl_router::Billing;
use serde_json::json;

use super::super::{
    AccountSnapshot, AttentionInputs, AttentionItem, AttentionKind, build, credential_cause,
};
use super::*;
use crate::commands::doctor::daemon_attention::{DaemonAttention, parse, render};

const NOW: i64 = 1_800_000_000_000;
const MIN: i64 = 60_000;
const REASONS: [RenewalFailureReason; 7] = [
    Network,
    TokenEndpoint,
    Refused,
    CredentialsLocked,
    NotSaved,
    CredentialsDamaged,
    CredentialsUnreadable,
];

fn login(provider: &str, label: Option<&str>) -> SeatFix {
    SeatFix::Login {
        provider: provider.to_string(),
        label: label.map(str::to_string),
    }
}

fn failing(reason: RenewalFailureReason) -> RefreshFailure {
    RefreshFailure {
        since_ms: NOW - 3 * MIN,
        reason,
        is_retried: true,
    }
}

const fn marked(cause: UnusableCause) -> CredentialState {
    CredentialState::Unusable {
        cause,
        since_ms: NOW - 3 * MIN,
    }
}

const PARKED: CredentialState = CredentialState::Parked {
    reason: UpstreamReason::CredentialInvalid,
    until_ms: NOW + 40 * MIN,
};

fn account(credential: CredentialState, failure: RefreshFailure, fix: &SeatFix) -> AccountSnapshot {
    let Remedy { fix, remediation } = Remedy::of(fix, failure_behind(&credential, Some(&failure)));
    AccountSnapshot {
        account: "anthropic#work".to_string(),
        display: "acct-entry (work)".to_string(),
        credential,
        fix,
        remediation,
        refresh_failure: Some(failure),
        poll_failure: None,
        windows: Vec::new(),
        billing: Billing::Unknown,
        billing_fresh: false,
    }
}

fn inputs(accounts: Vec<AccountSnapshot>) -> AttentionInputs {
    AttentionInputs {
        now_ms: NOW,
        accounts,
        ..AttentionInputs::default()
    }
}

fn only_item(credential: CredentialState, failure: RefreshFailure) -> AttentionItem {
    let fix = login("anthropic", Some("work"));
    let mut items = build(&inputs(vec![account(credential, failure, &fix)])).items;
    assert_eq!(items.len(), 1, "{items:?}");
    items.remove(0)
}

#[cfg(unix)]
const UNREADABLE_WORDS: &str = "the renewed login could not be saved: credentials.json cannot be \
     read by routectl or is open to other users";
#[cfg(not(unix))]
const UNREADABLE_WORDS: &str =
    "the renewed login could not be saved: credentials.json cannot be read by routectl";

const fn words(reason: RenewalFailureReason) -> (&'static str, &'static str) {
    match reason {
        Network => ("no answer from the provider's login server", "network"),
        TokenEndpoint => (
            "the provider's login server did not renew it",
            "token_endpoint",
        ),
        Refused => ("the provider refused the stored login", "refresh_expired"),
        CredentialsLocked => (
            "the renewed login waits to be saved: another routectl process has locked the \
             credentials file",
            "credentials_locked",
        ),
        NotSaved => ("the renewed login could not be saved", "credentials_file"),
        CredentialsDamaged => (
            "the renewed login could not be saved: credentials.json is damaged or from another \
             routectl version",
            "credentials_damaged",
        ),
        CredentialsUnreadable => (UNREADABLE_WORDS, "credentials_unreadable"),
    }
}

#[test]
fn a_failing_refresh_is_listed_with_its_age_and_reason() {
    for reason in REASONS {
        let (words, token) = words(reason);

        let item = only_item(CredentialState::Usable, failing(reason));

        assert_eq!(item.kind, AttentionKind::AccountRefreshFailing);
        assert_eq!(
            item.cause,
            format!("Token refresh failing, for 3 min ({words})")
        );
        assert_eq!(item.raw_token, format!("refresh_failing ({token})"));
        assert_eq!(item.since_ms, Some(NOW - 3 * MIN));
    }
}

/// The mark says that the login cannot be used; a failing refresh says why,
/// where it is why.
#[test]
fn a_mark_is_worded_by_the_failing_refresh_behind_it() {
    for reason in REASONS {
        let (words, token) = words(reason);
        let rows = [
            (
                marked(UnusableCause::Unreadable),
                format!("Token refresh failing, for 3 min ({words})"),
                "Credential cannot be read, for 3 min",
                "credential_unusable (unreadable)",
            ),
            (
                marked(UnusableCause::Expired),
                format!("Login expired, for 3 min ({words})"),
                "Login expired, for 3 min",
                "credential_unusable (expired)",
            ),
            (
                marked(UnusableCause::NotLoggedIn),
                "Not logged in, for 3 min".to_string(),
                "Not logged in, for 3 min",
                "credential_unusable (not_logged_in)",
            ),
            (
                marked(UnusableCause::Revoked),
                "Login revoked by the provider, for 3 min".to_string(),
                "Login revoked by the provider, for 3 min",
                "credential_unusable (revoked)",
            ),
            (
                PARKED,
                "Credential refused by the provider, retried in 40 min".to_string(),
                "Credential refused by the provider, retried in 40 min",
                "account_parked (credential-invalid)",
            ),
        ];
        for (state, with_failure, without, mark) in rows {
            let item = only_item(state, failing(reason));

            assert_eq!(item.cause, with_failure);
            assert_eq!(item.raw_token, format!("{mark}; refresh_failing ({token})"));
            assert_eq!(
                credential_cause(&state, None, NOW).as_deref(),
                Some(without)
            );
        }
    }
}

const SAVE_ADVICE: &str = "make sure credentials.json can be written (free disk space, write \
     permission); routectl then saves the login by itself, usually within a minute. Do not \
     restart routectl before that";
const REPAIR_ADVICE: &str = "repair credentials.json; routectl then saves the login by itself, \
     usually within a minute. Do not restart routectl before that";
#[cfg(unix)]
const OPEN_ADVICE: &str = "make credentials.json readable for the user routectl runs as and no \
     one else (mode 0600); routectl then saves the login by itself, usually within a minute. Do \
     not restart routectl before that";
#[cfg(not(unix))]
const OPEN_ADVICE: &str = "make credentials.json readable for the user routectl runs as and no \
     one else; routectl then saves the login by itself, usually within a minute. Do not restart \
     routectl before that";

/// A sign-in is advised only where one helps, and waiting only where
/// something tries again.
#[test]
fn the_advice_follows_the_reason() {
    let work = login("anthropic", Some("work"));
    let bare = login("xai", None);
    let work_command = "routectl login anthropic --label work";
    let text = |remediation: &str| (None, Some(remediation.to_string()));
    let command = |fix: &str| (Some(fix.to_string()), None);
    let lock = "end the other routectl process that is suspended or hangs; the login is then \
                saved by itself";
    let rows = [
        (
            Network,
            true,
            &work,
            text("check the network connection; routectl tries again by itself"),
        ),
        (
            Network,
            false,
            &bare,
            text("check the network connection, then restart routectl"),
        ),
        (
            TokenEndpoint,
            true,
            &work,
            text(
                "routectl tries again by itself; if this goes on, run `routectl login anthropic \
                 --label work`",
            ),
        ),
        (
            TokenEndpoint,
            true,
            &bare,
            text("routectl tries again by itself; if this goes on, run `routectl login xai`"),
        ),
        (
            TokenEndpoint,
            false,
            &bare,
            text("restart routectl; if this goes on, run `routectl login xai`"),
        ),
        (Refused, true, &work, command(work_command)),
        (Refused, false, &bare, command("routectl login xai")),
        (CredentialsLocked, true, &work, text(lock)),
        (CredentialsLocked, false, &bare, text(lock)),
        (NotSaved, true, &work, text(SAVE_ADVICE)),
        (NotSaved, false, &bare, text(SAVE_ADVICE)),
    ];
    let repairs = [&work, &bare].into_iter().flat_map(|fix| {
        [
            (CredentialsDamaged, true, fix, text(REPAIR_ADVICE)),
            (CredentialsUnreadable, true, fix, text(OPEN_ADVICE)),
        ]
    });
    for (reason, is_retried, fix, expected) in rows.into_iter().chain(repairs) {
        let failure = RefreshFailure {
            is_retried,
            ..failing(reason)
        };

        let remedy = Remedy::of(fix, Some(&failure));
        let sentence = remedy_sentence(fix, Some(&failure));

        let case = format!("{reason:?}, tried again: {is_retried}");
        assert_eq!(
            (remedy.fix.clone(), remedy.remediation.clone()),
            expected,
            "{case}"
        );
        let in_words = remedy
            .remediation
            .unwrap_or_else(|| format!("run `{}`", remedy.fix.unwrap()));
        assert_eq!(sentence, in_words, "{case}");
    }
}

/// A login whose command cannot be quoted: the advice ends with the sentence
/// that says so, and doctor shows it whole.
#[test]
fn the_advice_for_a_login_without_a_printable_command_names_none() {
    use crate::commands::rerun::{NO_EXACT_COMMAND, NO_EXACT_LOGIN_COMMAND};
    for (label, sentence) in [
        ("wo\u{200b}rk", NO_EXACT_LOGIN_COMMAND),
        ("a`x`b", NO_EXACT_COMMAND),
    ] {
        for (reason, is_retried, start) in [
            (TokenEndpoint, true, "routectl tries again by itself"),
            (TokenEndpoint, false, "restart routectl"),
        ] {
            let failure = RefreshFailure {
                is_retried,
                ..failing(reason)
            };
            let fix = login("anthropic", Some(label));

            let list = build(&inputs(vec![account(
                CredentialState::Usable,
                failure,
                &fix,
            )]));
            let item = &list.items[0];

            let expected = format!("{start}; {sentence}");
            assert_eq!(item.fix, None);
            assert_eq!(item.remediation.as_deref(), Some(expected.as_str()));
            let printed = printed_by_doctor(&serde_json::to_value(&list).unwrap());
            let line = format!("      remediation: {expected}");
            assert!(printed.contains(&line), "{printed:#?}");
        }
    }
}

fn printed_by_doctor(list: &serde_json::Value) -> Vec<String> {
    let mut data = list.clone();
    data["coverage"] = json!({"doctor": "current"});
    let body = json!({"schema_version": 1, "as_of": "2026-01-01T00:00:00Z", "data": data});
    let parsed = parse(body.to_string().as_bytes()).expect("doctor reads the list");
    render(&DaemonAttention {
        address: "http://127.0.0.1:1".to_string(),
        schema_version: parsed.schema_version,
        as_of: parsed.as_of,
        data: parsed.data,
        list: parsed.list,
    })
}

/// A cause of a sign-in keeps the command, whatever the last refresh failed
/// on.
#[test]
fn a_login_that_needs_a_sign_in_keeps_its_command() {
    for state in [
        marked(UnusableCause::NotLoggedIn),
        marked(UnusableCause::Revoked),
        PARKED,
    ] {
        let item = only_item(state, failing(Network));

        assert_eq!(
            item.fix.as_deref(),
            Some("routectl login anthropic --label work"),
            "{state:?}"
        );
        assert_eq!(item.remediation, None, "{state:?}");
    }
}

#[test]
fn the_verdict_goes_on_after_the_reason() {
    let fix = login("anthropic", Some("work"));
    let first = account(CredentialState::Usable, failing(Network), &fix);
    let second = AccountSnapshot {
        account: "xai".to_string(),
        ..first.clone()
    };

    let verdict = build(&inputs(vec![first, second])).verdict;

    assert_eq!(
        verdict.text,
        "acct-entry (work): Token refresh failing, for 3 min (no answer from the provider's \
         login server), and 1 more"
    );
}
