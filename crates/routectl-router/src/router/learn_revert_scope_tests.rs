//! Where the revert does not reach and what bounds it: a path the body
//! lacks, a translation lane, a routectl-added path no declaration explains
//! (warned, then left to the learners), a second rejection after a revert,
//! the once-per-target and per-request bounds, and the one unrevertible
//! site whose rejection still reaches the proposers.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::stream::BoxStream;
use routectl_core::wire_check::{DeclaredEdit, EditKind, EditSite, IngressDialect};
use routectl_core::{ChatChunk, ChatRequest, ChatResponse, Result};
use serde_json::json;

use super::super::super::field_repair::TEST_UNSUPPORTED_SENTINEL;
use super::super::super::repair_budget::REPAIRS_PER_REQUEST;
use super::super::RevertState;
use super::*;
use crate::wire_check_state::FieldRepairOutcome;

fn carry_test_row(req: &mut ChatRequest) {
    req.user = Some(TEST_UNSUPPORTED_SENTINEL.to_string());
}

/// Refuse the placed cache marker, then the closed-table test field, then serve.
fn refuse_cache_marker_then_test_row(req: &ChatRequest) -> Result<()> {
    refuse_cache_marker_while_carried(req)?;
    refuse_test_row_while_carried(req)
}

/// Refuse the operator extra, then the closed-table test field, then serve.
fn refuse_op_key_then_test_row(req: &ChatRequest) -> Result<()> {
    refuse_op_key_while_carried(req)?;
    refuse_test_row_while_carried(req)
}

/// A provider that answers its `expired_on`-th call (counting from one)
/// with an expired-token 401 in place of the scripted answer, and counts the
/// auth refreshes the router asks of it.
struct ExpiresOnce {
    inner: Arc<ScriptedProvider>,
    expired_on: Option<usize>,
    refreshes: AtomicUsize,
}

impl ExpiresOnce {
    fn new(answer: Answer, expired_on: Option<usize>) -> Arc<Self> {
        Arc::new(Self {
            inner: ScriptedProvider::new(Some(faithful), answer),
            expired_on,
            refreshes: AtomicUsize::new(0),
        })
    }

    fn expired_now(&self) -> bool {
        self.expired_on == Some(self.inner.calls())
    }
}

fn expired_token() -> Error {
    Error::upstream("scripted", 401, "token expired")
}

#[async_trait::async_trait]
impl Provider for ExpiresOnce {
    fn id(&self) -> &'static str {
        "scripted"
    }
    fn normalize_request(&self, req: &ChatRequest) -> Result<Value> {
        self.inner.normalize_request(req)
    }
    fn normalize_response(&self, raw: Value) -> Result<ChatResponse> {
        self.inner.normalize_response(raw)
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        let answered = self.inner.complete(req).await;
        if self.expired_now() {
            return Err(expired_token());
        }
        answered
    }
    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        let answered = self.inner.stream(req).await;
        if self.expired_now() {
            return Err(expired_token());
        }
        answered
    }
    async fn on_auth_failure(&self) -> Result<routectl_core::AuthRecovery> {
        self.refreshes.fetch_add(1, Ordering::SeqCst);
        Ok(routectl_core::AuthRecovery::Renewed)
    }
}

/// One reverted dispatch whose outcome may arrive across an auth refresh.
struct SettleRow {
    name: &'static str,
    /// The operator extra on the entry; empty places a cache marker instead.
    extras: &'static str,
    answer: Answer,
    /// The call answered with an expired-token 401, if any.
    expired_on: Option<usize>,
    calls: usize,
    findings: &'static [(&'static str, FieldRepairOutcome)],
}

/// An edit's revert awaits the outcome of the body it re-sent. An auth refresh
/// re-sends that same body, so the revert is credited when the refreshed
/// retry succeeds; a definitive failure settles it unrepaired, even when a
/// later repair then serves the request. An undone config setting stays off the
/// target, so it is credited whenever the target serves.
#[tokio::test]
async fn a_revert_is_settled_by_a_definitive_outcome_not_by_an_auth_refresh() {
    let rows = [
        SettleRow {
            name: "revert, 401, refresh, served",
            extras: OPERATOR_EXTRA,
            answer: refuse_op_key_while_carried,
            expired_on: Some(2),
            calls: 3,
            findings: &[("routectl_added", FieldRepairOutcome::Repaired)],
        },
        SettleRow {
            name: "revert, 401, refresh, rejected again, field repair serves",
            extras: OPERATOR_EXTRA,
            answer: refuse_op_key_then_test_row,
            expired_on: Some(2),
            calls: 4,
            findings: &[("routectl_added", FieldRepairOutcome::Repaired); 2],
        },
        SettleRow {
            name: "revert, rejected again, field repair serves",
            extras: OPERATOR_EXTRA,
            answer: refuse_op_key_then_test_row,
            expired_on: None,
            calls: 3,
            findings: &[("routectl_added", FieldRepairOutcome::Repaired); 2],
        },
        SettleRow {
            name: "marker reverted, rejected again, field repair serves",
            extras: "",
            answer: refuse_cache_marker_then_test_row,
            expired_on: None,
            calls: 3,
            findings: &[
                ("routectl_added", FieldRepairOutcome::Unrepaired),
                ("routectl_added", FieldRepairOutcome::Repaired),
            ],
        },
        SettleRow {
            name: "marker reverted, 401, refresh, served",
            extras: "",
            answer: refuse_cache_marker_while_carried,
            expired_on: Some(2),
            calls: 3,
            findings: &[("routectl_added", FieldRepairOutcome::Repaired)],
        },
    ];
    for surface in SURFACES {
        for row in &rows {
            let name = format!("{surface:?} {}", row.name);
            let provider = ExpiresOnce::new(row.answer, row.expired_on);
            let block = format!("{ANTHROPIC}{}", row.extras);
            let router = router_over(
                &block,
                row.extras.is_empty(),
                &[Arc::clone(&provider) as Arc<dyn Provider>],
            );
            let mut req = anthropic_request();
            carry_test_row(&mut req);

            let outcome = dispatch(&router, surface, req).await;

            assert_eq!(provider.inner.calls(), row.calls, "{name}: upstream calls");
            assert_eq!(
                provider.refreshes.load(Ordering::SeqCst),
                usize::from(row.expired_on.is_some()),
                "{name}: auth refreshes"
            );
            assert!(outcome.served, "{name}: premise, the request is served");
            assert_eq!(
                rejections(&router.wire_check_snapshot()),
                row.findings,
                "{name}: one finding per rejection"
            );
        }
    }
}

/// A path the body that went out does not carry is ignored as before: no
/// declaration is matched against it, no revert runs and no warning names it.
#[tokio::test]
async fn a_rejection_naming_a_path_the_body_lacks_is_ignored_without_a_warning() {
    run_rows(&[
        Row {
            name: "a client value the operator rewrote, lost on the way out",
            extras: OPERATOR_EXTRA,
            cache: false,
            request: || {
                request_with(
                    IngressDialect::Anthropic,
                    &json!({"metadata": {"op_key": "client"}}),
                    true,
                )
            },
            shape: op_key_dropped,
            answer: |_| Err(rejection(OP_KEY_PATH)),
            calls: 1,
            served: false,
            field_repairs: 0,
            findings: &[("client_changed", FieldRepairOutcome::Unrepaired)],
            warning: None,
        },
        Row {
            name: "operator extra declared but not sent",
            extras: OPERATOR_EXTRA,
            cache: false,
            request: anthropic_request,
            shape: client_only,
            answer: refuse_op_key_while_carried,
            calls: 1,
            served: false,
            field_repairs: 0,
            findings: &[("unlocalized", FieldRepairOutcome::Unrepaired)],
            warning: None,
        },
    ])
    .await;
}

/// Router edits are declared on fidelity lanes only, and on a translation
/// lane the client's pointers are not the egress's: even an edit the egress
/// declares at the rejected path of a client's value is not reverted, and
/// nothing warns.
#[tokio::test]
async fn a_translation_lane_neither_reverts_nor_warns() {
    for surface in SURFACES {
        let edit = DeclaredEdit::new(EditSite::DialectFieldStrip, MASKED_OP_KEY, EditKind::Add)
            .expect("a matchable pattern");
        let provider = ScriptedProvider::declaring(faithful, refuse_op_key_while_carried, edit);
        let router = router(ANTHROPIC, false, &[Arc::clone(&provider)]);
        let client = json!({"metadata": {"op_key": "client"}});
        let req = request_with(IngressDialect::Chat, &client, true);

        let outcome = dispatch(&router, surface, req).await;

        assert_eq!(provider.calls(), 1, "{surface:?}: not re-sent");
        assert!(!outcome.served, "{surface:?}");
        assert_eq!(
            rejections(&router.wire_check_snapshot()),
            [("n_a", FieldRepairOutcome::Unrepaired)],
            "{surface:?}"
        );
        assert!(
            warned(&outcome.events).is_empty(),
            "{surface:?}: no warning"
        );
        assert_nothing_learned(&router, &outcome, &format!("{surface:?}"));
    }
}

/// A path routectl added with no declaration explaining it still warns, then
/// goes to the learners exactly as it would have: the field repair answers it.
#[tokio::test]
async fn an_undeclared_routectl_added_path_warns_and_falls_through_to_the_learners() {
    run_rows(&[Row {
        name: "closed-table field added without a declaration",
        extras: "",
        cache: false,
        request: || {
            let mut req = anthropic_request();
            carry_test_row(&mut req);
            req
        },
        shape: faithful,
        answer: refuse_test_row_while_carried,
        calls: 2,
        served: true,
        field_repairs: 1,
        findings: &[("routectl_added", FieldRepairOutcome::Repaired)],
        warning: Some((
            ANTHROPIC_LANE,
            "/routectl_test_unsupported_field",
            "undeclared",
        )),
    }])
    .await;
}

/// Refuse the operator extra while carried, then the placed top-level cache
/// marker while carried, then serve.
fn refuse_op_key_then_cache_marker(req: &ChatRequest) -> Result<()> {
    refuse_op_key_while_carried(req)?;
    refuse_cache_marker_while_carried(req)
}

/// Refuse the top-level cache marker, then the system block's, while carried.
fn refuse_both_cache_markers(req: &ChatRequest) -> Result<()> {
    refuse_cache_marker_while_carried(req)?;
    refuse_system_marker_while_carried(req)
}

/// A target reverts one edit of routectl's own at most: a second one rejected on
/// the same target is not reverted, though budget remains.
#[tokio::test]
async fn a_target_reverts_at_most_one_edit() {
    for surface in SURFACES {
        let provider = ScriptedProvider::new(Some(faithful), refuse_both_cache_markers);
        let router = router(ANTHROPIC, true, &[Arc::clone(&provider)]);

        let outcome = dispatch(&router, surface, system_block_request()).await;

        assert_eq!(provider.calls(), 2, "{surface:?}");
        assert!(!outcome.served, "{surface:?}");
        assert_eq!(
            rejections(&router.wire_check_snapshot()),
            [("routectl_added", FieldRepairOutcome::Unrepaired); 2],
            "{surface:?}"
        );
        let paths: Vec<String> = warned(&outcome.events)
            .into_iter()
            .map(|(_, path, _)| path)
            .collect();
        assert_eq!(
            paths,
            ["/cache_control", "/system/0/cache_control"],
            "{surface:?}: each rejected edit warns"
        );
    }
}

/// The undo of a config setting leaves the target its one revert: both rejected
/// edits are undone and the request is served.
#[tokio::test]
async fn an_undone_setting_leaves_the_revert_of_an_edit() {
    for surface in SURFACES {
        let provider = ScriptedProvider::new(Some(faithful), refuse_op_key_then_cache_marker);
        let block = format!("{ANTHROPIC}{OPERATOR_EXTRA}");
        let router = router(&block, true, &[Arc::clone(&provider)]);

        let outcome = dispatch(&router, surface, anthropic_request()).await;

        assert_eq!(provider.calls(), 3, "{surface:?}: both edits are undone");
        assert!(outcome.served, "{surface:?}");
        assert_eq!(
            rejections(&router.wire_check_snapshot()),
            [("routectl_added", FieldRepairOutcome::Repaired); 2],
            "{surface:?}"
        );
        let sites: Vec<String> = warned(&outcome.events)
            .into_iter()
            .map(|(_, _, site)| site)
            .collect();
        assert_eq!(
            sites,
            ["operator_payload_extras", "cache_placement"],
            "{surface:?}: each rejected edit warns"
        );
    }
}

/// The revert draws the one per-request repair budget. A chain whose
/// reverted retries each fall back spends it on the targets ahead of the
/// last; the last target's rejection finds it spent and is not re-sent.
#[tokio::test]
async fn a_spent_repair_budget_leaves_the_rejection_unrepaired() {
    const TARGETS: usize = REPAIRS_PER_REQUEST as usize + 1;
    for surface in SURFACES {
        let providers: Vec<_> = (0..TARGETS)
            .map(|_| ScriptedProvider::new(Some(faithful), refuse_op_key_then_unavailable))
            .collect();
        let block = format!("{ANTHROPIC}{OPERATOR_EXTRA}");
        let router = router(&block, false, &providers);

        let outcome = dispatch(&router, surface, anthropic_request()).await;

        let calls: Vec<usize> = providers.iter().map(|p| p.calls()).collect();
        let mut expected = vec![2; TARGETS - 1];
        expected.push(1);
        assert_eq!(
            calls, expected,
            "{surface:?}: the last target is not re-sent"
        );
        assert!(!outcome.served, "{surface:?}");
        assert_eq!(
            rejections(&router.wire_check_snapshot()),
            [("routectl_added", FieldRepairOutcome::Unrepaired); TARGETS],
            "{surface:?}: one finding per rejection"
        );
        assert_nothing_learned(&router, &outcome, &format!("{surface:?}"));
    }
}

/// Two operator leaves under a masked container, each declared at the same
/// masked pattern.
const TWO_MASKED_LEAVES: &str = "payload_extras = { metadata = { op_a = \"v\", op_b = \"v\" } }\n";

fn carries_metadata_leaf(req: &ChatRequest, leaf: &str) -> bool {
    req.provider_extras
        .as_ref()
        .and_then(|extras| extras.get("metadata"))
        .and_then(|metadata| metadata.get(leaf))
        .is_some()
}

/// Refuse `op_b` while carried, then `op_a` while carried, then serve.
fn refuse_op_b_then_op_a(req: &ChatRequest) -> Result<()> {
    for leaf in ["op_b", "op_a"] {
        if carries_metadata_leaf(req, leaf) {
            return Err(value_rejection(&format!("metadata.{leaf}")));
        }
    }
    Ok(())
}

/// Reverting one operator leaf leaves the other leaf, still on the retry,
/// declared: a second rejection naming it is laid to the operator's edit and
/// undone too, never to an undeclared routectl addition the learners would read.
#[tokio::test]
async fn reverting_one_masked_leaf_keeps_its_sibling_declared() {
    run_rows(&[Row {
        name: "op_b reverted, then op_a rejected",
        extras: TWO_MASKED_LEAVES,
        cache: false,
        request: anthropic_request,
        shape: faithful,
        answer: refuse_op_b_then_op_a,
        calls: 3,
        served: true,
        field_repairs: 0,
        findings: &[("routectl_added", FieldRepairOutcome::Repaired); 2],
        warning: Some((ANTHROPIC_LANE, MASKED_OP_KEY, "operator_payload_extras")),
    }])
    .await;
}

/// A request whose client sent no `metadata` container at all.
fn no_container_request() -> ChatRequest {
    request_with(IngressDialect::Anthropic, &json!({}), true)
}

/// Where the client sent no container, the operator's container is declared
/// with each of its leaves: a rejection naming one leaf reverts that leaf
/// alone, and its sibling stays on the retry, still declared.
#[tokio::test]
async fn a_leaf_under_an_operator_added_container_reverts_alone() {
    run_rows(&[
        Row {
            name: "the one leaf reverted, the retry serves",
            extras: OPERATOR_EXTRA,
            cache: false,
            request: no_container_request,
            shape: faithful,
            answer: refuse_op_key_while_carried,
            calls: 2,
            served: true,
            field_repairs: 0,
            findings: &[("routectl_added", FieldRepairOutcome::Repaired)],
            warning: Some((ANTHROPIC_LANE, MASKED_OP_KEY, "operator_payload_extras")),
        },
        Row {
            name: "op_b reverted, then its sibling op_a rejected",
            extras: TWO_MASKED_LEAVES,
            cache: false,
            request: no_container_request,
            shape: faithful,
            answer: refuse_op_b_then_op_a,
            calls: 3,
            served: true,
            field_repairs: 0,
            findings: &[("routectl_added", FieldRepairOutcome::Repaired); 2],
            warning: Some((ANTHROPIC_LANE, MASKED_OP_KEY, "operator_payload_extras")),
        },
    ])
    .await;
}

/// The declared path of the closed-table test field, as a pointer pattern.
const TEST_ROW_POINTER: &str = "/routectl_test_unsupported_field";

/// One dispatch of the closed-table test field, refused while carried, on a
/// provider that declares `site` wrote that field.
async fn dispatch_test_row_declared_by(
    site: EditSite,
    surface: Surface,
) -> (Arc<ScriptedProvider>, Router, Outcome) {
    let edit =
        DeclaredEdit::new(site, TEST_ROW_POINTER, EditKind::Add).expect("a matchable pattern");
    let provider = ScriptedProvider::declaring(faithful, refuse_test_row_while_carried, edit);
    let router = router(ANTHROPIC, false, &[Arc::clone(&provider)]);
    let mut req = anthropic_request();
    carry_test_row(&mut req);
    let outcome = dispatch(&router, surface, req).await;
    (provider, router, outcome)
}

/// A required field routectl wrote with its own value cannot be reverted,
/// yet the upstream refusing it still says what it accepts: the rejection
/// reaches the field repair, whose retry serves and learns. A declined revert
/// answered nothing, so the finding takes the field repair's outcome.
#[tokio::test]
async fn an_unrevertible_required_field_default_reaches_the_field_repair() {
    for surface in SURFACES {
        let (provider, router, outcome) =
            dispatch_test_row_declared_by(EditSite::RequiredFieldDefault, surface).await;

        assert_eq!(provider.calls(), 2, "{surface:?}: repaired and re-sent");
        assert!(outcome.served, "{surface:?}: the repaired retry serves");
        assert_eq!(outcome.field_repairs, 1, "{surface:?}: one field repair");
        assert_eq!(
            outcome.wire_reverts.len(),
            1,
            "{surface:?}: one revert record for the matched edit"
        );
        assert_eq!(
            outcome.wire_reverts[0].state,
            RevertState::Declined,
            "{surface:?}: the unrevertible edit declines its revert"
        );
        assert_eq!(
            router.field_verdicts().snapshot_len(),
            1,
            "{surface:?}: the repair learns a field verdict"
        );
        assert_eq!(
            rejections(&router.wire_check_snapshot()),
            [("routectl_added", FieldRepairOutcome::Repaired)],
            "{surface:?}: the field repair is the finding's outcome"
        );
        assert_eq!(
            warned(&outcome.events),
            [(
                ANTHROPIC_LANE.to_owned(),
                TEST_ROW_POINTER.to_owned(),
                "required_field_default".to_owned()
            )],
            "{surface:?}: the matched edit warns"
        );
    }
}

/// The token-count walk answers the same rejection the same way: the
/// unrevertible required-field default reaches the field repair, whose
/// repaired count is the one returned. A count settles no verdict.
#[tokio::test]
async fn an_unrevertible_required_field_default_reaches_the_count_repair() {
    let edit = DeclaredEdit::new(
        EditSite::RequiredFieldDefault,
        TEST_ROW_POINTER,
        EditKind::Add,
    )
    .expect("a matchable pattern");
    let provider = ScriptedProvider::declaring(faithful, refuse_test_row_while_carried, edit);
    let router = router(ANTHROPIC, false, &[Arc::clone(&provider)]);
    let mut req = anthropic_request();
    carry_test_row(&mut req);

    let counted = router.count_tokens(req).await;

    assert!(counted.is_ok(), "the repaired count serves: {counted:?}");
    assert_eq!(provider.calls(), 2, "repaired and re-counted");
}

/// Every other unrevertible site keeps the refusal of a field from the
/// proposers, though the field table names the path the declaration covers:
/// the refusal names no value to send instead, so it may be routectl's own
/// error and teaches nothing.
///
/// Mutation check: drop the named-value condition in
/// `names_a_value_for_declared_edits` -> red.
#[tokio::test]
async fn a_refused_field_at_another_unrevertible_site_reaches_no_proposer() {
    for site in [
        EditSite::Preflight,
        EditSite::FieldRepair,
        EditSite::MaxTokensRename,
        EditSite::LegacyFieldFold,
        EditSite::ThinkingSamplingClamp,
    ] {
        for surface in SURFACES {
            let name = format!("{site:?} {surface:?}");
            let (provider, router, outcome) = dispatch_test_row_declared_by(site, surface).await;

            assert_eq!(provider.calls(), 1, "{name}: not re-sent");
            assert!(!outcome.served, "{name}");
            assert_eq!(outcome.field_repairs, 0, "{name}: no field repair");
            assert_eq!(
                rejections(&router.wire_check_snapshot()),
                [("routectl_added", FieldRepairOutcome::Unrepaired)],
                "{name}"
            );
            assert_eq!(
                warned(&outcome.events),
                [(
                    ANTHROPIC_LANE.to_owned(),
                    TEST_ROW_POINTER.to_owned(),
                    site.label().to_owned()
                )],
                "{name}"
            );
            assert_nothing_learned(&router, &outcome, &name);
        }
    }
}

const LIMIT_POINTER: &str = "/max_tokens";
const SENT_LIMIT: u32 = 32_000;
const NAMED_LIMIT: u32 = 16_000;

/// A faithful body that also carries the request's output limit.
fn with_limit(req: &ChatRequest, client: Value) -> Value {
    let mut body = faithful(req, client);
    body["max_tokens"] = json!(req.max_tokens);
    body
}

/// An anthropic-api 400 carrying `message` while the request asks for more
/// than [`NAMED_LIMIT`].
fn refuse_limit_with(req: &ChatRequest, message: &str) -> Result<()> {
    if req.max_tokens.is_none_or(|sent| sent <= NAMED_LIMIT) {
        return Ok(());
    }
    let body = json!({
        "type": "error",
        "error": {"type": "invalid_request_error", "message": message},
    });
    Err(Error::upstream("scripted", 400, body.to_string()))
}

fn refuse_naming_the_limit(req: &ChatRequest) -> Result<()> {
    let message = format!(
        "max_tokens: {SENT_LIMIT} > {NAMED_LIMIT}, which is the maximum allowed number of \
         output tokens for some-model"
    );
    refuse_limit_with(req, &message)
}

fn refuse_naming_no_limit(req: &ChatRequest) -> Result<()> {
    refuse_limit_with(req, "max_tokens: Input should be a valid integer")
}

fn refuse_naming_the_limit_sent(req: &ChatRequest) -> Result<()> {
    let message = format!(
        "max_tokens: {SENT_LIMIT} > {SENT_LIMIT}, which is the maximum allowed number of \
         output tokens for some-model"
    );
    refuse_limit_with(req, &message)
}

fn refuse_the_limit_field(req: &ChatRequest) -> Result<()> {
    refuse_limit_with(req, &format!("max_tokens: {REFUSED_FIELD}"))
}

/// A refused output limit at a declared edit is repaired and learned only
/// when every edit there put a replaceable value and the refusal names the
/// limit to send instead. At any other site, alone or beside a value site, and
/// for a refusal naming no usable limit at any site, it stops: one call,
/// nothing learned.
///
/// Mutation checks: let `names_a_value_for_declared_edits` answer for every
/// site -> red on the clamp site; answer for any matched site in
/// `made_only_at` -> red on the clamp beside a pre-flight; drop a site from
/// `REPLACEABLE_VALUE_SITES`
/// -> red on that site (the required-field default passes by its own rule
/// too).
#[tokio::test]
async fn a_limit_a_declared_edit_wrote_is_replaced_only_by_a_named_one_at_a_value_site() {
    let sites: [(&[EditSite], bool); 8] = [
        (&[EditSite::Preflight], true),
        (&[EditSite::FieldRepair], true),
        (&[EditSite::RequiredFieldDefault], true),
        (&[EditSite::MaxTokensRename], true),
        (&[EditSite::LegacyFieldFold], true),
        (&[EditSite::ThinkingSamplingClamp], false),
        (&[EditSite::Preflight, EditSite::LegacyFieldFold], true),
        (
            &[EditSite::Preflight, EditSite::ThinkingSamplingClamp],
            false,
        ),
    ];
    let answers: [(&str, Answer, bool); 4] = [
        ("the limit named", refuse_naming_the_limit, true),
        ("no limit named", refuse_naming_no_limit, false),
        ("the limit sent named", refuse_naming_the_limit_sent, false),
        ("the field refused", refuse_the_limit_field, false),
    ];
    for (declared, are_value_sites) in sites {
        for (answer_name, answer, names_value) in answers {
            for surface in SURFACES {
                let name = format!("{declared:?}, {answer_name}, {surface:?}");
                let edits = declared
                    .iter()
                    .map(|site| DeclaredEdit::new(*site, LIMIT_POINTER, EditKind::Add))
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .expect("matchable patterns");
                let provider = ScriptedProvider::declaring_all(with_limit, answer, edits);
                let router = router(ANTHROPIC, false, &[Arc::clone(&provider)]);
                let mut req = anthropic_request();
                req.max_tokens = Some(SENT_LIMIT);

                let outcome = dispatch(&router, surface, req).await;

                let repaired = are_value_sites && names_value;
                assert_eq!(outcome.served, repaired, "{name}");
                assert_eq!(outcome.field_repairs, usize::from(repaired), "{name}");
                assert_eq!(provider.calls(), 1 + usize::from(repaired), "{name}");
                if repaired {
                    assert_eq!(outcome.learned, 1, "{name}");
                } else {
                    assert_nothing_learned(&router, &outcome, &name);
                }
            }
        }
    }
}

const ANTHROPIC_VERSION: &str = "anthropic_version";

/// A faithful body that also carries routectl's `anthropic_version`.
fn with_anthropic_version(req: &ChatRequest, client: Value) -> Value {
    let mut body = faithful(req, client);
    body[ANTHROPIC_VERSION] = json!("routectl-version");
    body
}

fn refuse_anthropic_version(_: &ChatRequest) -> Result<()> {
    Err(rejection(ANTHROPIC_VERSION))
}

/// A required-field default at a path no closed-table row names reaches the
/// proposers and none answers it: no re-send (so no repair budget drawn), no
/// repair, nothing learned.
#[tokio::test]
async fn an_unrevertible_required_field_default_with_no_row_proceeds_inert() {
    for surface in SURFACES {
        let edit = DeclaredEdit::new(
            EditSite::RequiredFieldDefault,
            "/anthropic_version",
            EditKind::Add,
        )
        .expect("a matchable pattern");
        let provider =
            ScriptedProvider::declaring(with_anthropic_version, refuse_anthropic_version, edit);
        let router = router(ANTHROPIC, false, &[Arc::clone(&provider)]);

        let outcome = dispatch(&router, surface, anthropic_request()).await;

        assert_eq!(provider.calls(), 1, "{surface:?}: not re-sent");
        assert!(!outcome.served, "{surface:?}");
        assert_eq!(outcome.field_repairs, 0, "{surface:?}: no field repair");
        assert_eq!(
            rejections(&router.wire_check_snapshot()),
            [("routectl_added", FieldRepairOutcome::Unrepaired)],
            "{surface:?}"
        );
        assert_eq!(
            warned(&outcome.events),
            [(
                ANTHROPIC_LANE.to_owned(),
                "/anthropic_version".to_owned(),
                "required_field_default".to_owned()
            )],
            "{surface:?}"
        );
        assert_nothing_learned(&router, &outcome, &format!("{surface:?}"));
    }
}

/// A faithful body whose one system block went out with other text than the
/// client sent.
fn system_text_rewritten(req: &ChatRequest, client: Value) -> Value {
    let mut body = faithful(req, client);
    body["system"][0]["text"] = json!("rewritten");
    body
}

/// A rejection laid to a declared edit, or left to the learners.
struct SystemRow {
    name: &'static str,
    edit: fn() -> DeclaredEdit,
    answer: Answer,
    /// The `routectl_edit_rejected` warning's path and edit site.
    warning: Option<(&'static str, &'static str)>,
}

/// A scalar-only rewrite explains a changed scalar client value to the wire
/// check and nothing else: a rejection at its path, even of a value routectl
/// changed, is never laid to it, so no revert is considered and the
/// rejection proceeds as it would with no declaration. An ordinary
/// declaration at the same path is still matched.
#[tokio::test]
async fn a_scalar_only_rewrite_is_never_matched_against_a_rejection() {
    let rows = [
        SystemRow {
            name: "scalar-only rewrite of the system container",
            edit: || DeclaredEdit::scalar_rewrite(EditSite::Cloak, "/system").expect("matchable"),
            answer: |_| Err(rejection("system")),
            warning: None,
        },
        SystemRow {
            name: "scalar-only rewrite of the block text",
            edit: || {
                DeclaredEdit::scalar_rewrite(EditSite::Cloak, "/system/0/text").expect("matchable")
            },
            answer: |_| Err(rejection("system.0.text")),
            warning: None,
        },
        SystemRow {
            name: "control: ordinary rewrite of the block text",
            edit: || {
                DeclaredEdit::new(EditSite::Cloak, "/system/0/text", EditKind::Rewrite)
                    .expect("matchable")
            },
            answer: |_| Err(rejection("system.0.text")),
            warning: Some(("/system/0/text", "cloak")),
        },
    ];
    for surface in SURFACES {
        for row in &rows {
            let name = format!("{surface:?} {}", row.name);
            let provider =
                ScriptedProvider::declaring(system_text_rewritten, row.answer, (row.edit)());
            let router = router(ANTHROPIC, false, &[Arc::clone(&provider)]);

            let outcome = dispatch(&router, surface, system_block_request()).await;

            assert_eq!(provider.calls(), 1, "{name}: not re-sent");
            assert!(!outcome.served, "{name}");
            assert_eq!(
                rejections(&router.wire_check_snapshot()),
                [("client_changed", FieldRepairOutcome::Unrepaired)],
                "{name}: premise, routectl changed the rejected value"
            );
            let expected: Vec<(String, String, String)> = row
                .warning
                .iter()
                .map(|(path, site)| (ANTHROPIC_LANE.into(), (*path).into(), (*site).into()))
                .collect();
            assert_eq!(warned(&outcome.events), expected, "{name}: the warning");
            assert_eq!(
                outcome.wire_reverts.len(),
                usize::from(row.warning.is_some()),
                "{name}: a revert record only for a matched edit"
            );
            assert_nothing_learned(&router, &outcome, &name);
        }
    }
}
