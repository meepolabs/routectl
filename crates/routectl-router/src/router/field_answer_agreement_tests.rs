// The action a read-only surface shows for a learned field refusal, against
// what dispatch does with a request that carries the field on the same router.
// An `include!`d FRAGMENT of `field_preflight_order_tests.rs`, inside its
// `order` module, sharing the pair of targets and the per-row requests.

use crate::capability_precedence::{CellContext, DisplayInputs, LearnedInput, resolve_display};
use crate::router::LearnedFieldAnswers;

/// What became of the field on one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    /// The first target served, and its last body did not carry the field.
    Adjusted,
    /// The second target served and the first was not called.
    Moved,
    /// The first target served the field as asked.
    AsAsked,
}

/// The action the display mode resolves for `path` on the first target's lane
/// under `nickname`, with the learned layer read as the status surfaces read it.
fn shown_action(pair: &Pair, nickname: &str, path: &str) -> &'static str {
    let entries = pair.router.learned_capability_snapshot();
    let now = std::time::Instant::now();
    let answers = pair.router.learned_field_answers(&entries, now);
    action_with(pair, nickname, path, &answers)
}

fn action_with(
    pair: &Pair,
    nickname: &str,
    path: &str,
    answers: &LearnedFieldAnswers,
) -> &'static str {
    let capability = key(path);
    let lane = crate::state_key::StateKey::parse(pair.lane).expect("a lane");
    let entry = pair
        .router
        .learned_capability_snapshot()
        .into_iter()
        .find(|entry| entry.state_key == pair.lane && entry.feature_key == capability)
        .expect("the refusal is resident");
    resolve_display(DisplayInputs {
        pinned: false,
        override_verdict: pair.router.override_registry().resolve(
            lane.provider_entry(),
            nickname,
            &capability,
            pair.router.provider_kind_for_state_key(pair.lane),
        ),
        learned: LearnedInput::from_entry(&entry, std::time::Instant::now()),
        field_answer: answers.get(pair.lane, &capability),
        seed: None,
        ctx: CellContext::for_lane(
            &pair.router.config,
            lane.provider_entry(),
            lane.upstream(),
            &capability,
        ),
    })
    .as_str()
}

/// Send one request and read off the bodies what became of the field.
async fn seen(pair: &Pair, req: ChatRequest, carries: impl Fn(&serde_json::Value) -> bool) -> Seen {
    let (a, b) = pair.bodies_of(Surface::Whole, req).await;
    match (a.last(), b.last()) {
        (Some(last), None) if carries(last) => Seen::AsAsked,
        (Some(_), None) => Seen::Adjusted,
        (None, Some(_)) => Seen::Moved,
        other => panic!("one target serves the request: {other:?}"),
    }
}

/// The action that is true for a refusal in force when dispatch did `seen`.
const fn action_of(seen: Seen) -> &'static str {
    match seen {
        Seen::Adjusted => "adjust",
        Seen::Moved => "route_away",
        Seen::AsAsked => "none",
    }
}

/// Every table row that can order a chain, on its direct entry and on a Mantle
/// one: the shown action is the one dispatch takes, confirmed or not, and what
/// a start on this ledger would do is what the confirmed router does.
///
/// Mutation checks: answer `Adjust` whatever `blocked_reason` says -> red on
/// every unconfirmed row; answer `MoveTarget` always -> red on every confirmed
/// one; read zero confirmations in `LearnedFieldAnswers::at_start` -> red.
#[tokio::test]
async fn the_shown_action_is_what_dispatch_does_for_every_table_row() {
    for (entry, row, first) in ordering_rows() {
        for (confirmations, expected) in [(1, Seen::Adjusted), (0, Seen::Moved)] {
            // Arrange
            let name = format!("{} {entry} confirmations={confirmations}", row.path);
            let pair = Pair::with_first(egress_of(row), accept, &first);
            pair.refuse(row.path, repair_value(row), confirmations);

            // Act: the display first, so the request cannot change what it reads.
            let shown = shown_action(&pair, "m0", row.path);
            let entries = pair.router.learned_capability_snapshot();
            let at_start = LearnedFieldAnswers::at_start(&pair.router.config, &entries);
            let at_start = action_with(&pair, "m0", row.path, &at_start);
            let did = seen(&pair, req_carrying(row), |body| carries(row.path, body)).await;

            // Assert
            assert_eq!(did, expected, "{name}");
            assert_eq!(shown, action_of(did), "{name}");
            assert_eq!(at_start, "adjust", "{name}: a start confirms the refusal");
        }
    }
}

/// Everything that can stand between a table row and its repair, and what an
/// operator override says per nickname: the shown action is the one that is
/// true for what dispatch did.
///
/// Mutation checks, each red on the rows it names: drop the writer, suspension
/// or lane gate from `blocked_reason`; skip `stored_edit` in `answer`.
#[tokio::test]
async fn the_shown_action_is_what_dispatch_does_behind_every_gate() {
    type Arrange = fn(&mut Pair);
    struct Case {
        name: &'static str,
        entry: String,
        path: &'static str,
        arrange: Arrange,
        did: Seen,
        shown: &'static str,
    }
    let case = |name, entry: &str, path, arrange: Arrange, did, shown| Case {
        name,
        entry: entry.to_string(),
        path,
        arrange,
        did,
        shown,
    };
    let refused: Arrange = |pair| pair.refuse("temperature", None, 1);
    let with = |tail: &str| format!("{ANTHROPIC_API_TOML}{tail}");
    let force = |target: &str| {
        with(&format!(
            "[capability.overrides.\"{target}\"]\nforce_supported = [\"{}\"]\n",
            key("temperature")
        ))
    };
    let local = ANTHROPIC_API_TOML.replace("https://api.anthropic.com", "http://127.0.0.1:9/v1");
    let forwarded = ANTHROPIC_API_TOML
        .replace("literal:k", "forwarded")
        .replace("x-api-key", "bearer");
    let direct = ANTHROPIC_API_TOML;
    #[rustfmt::skip]
    let cases = [
        case("applied", direct, "temperature", refused, Seen::Adjusted, "adjust"),
        case("learning off", &with("[capability]\nenabled = false\n"), "temperature", refused,
             Seen::AsAsked, "none"),
        case("writes not durable", direct, "temperature", |pair| {
            pair.refuse("temperature", None, 1);
            pair.router.capability_health = None;
        }, Seen::Moved, "route_away"),
        case("unconfirmed", direct, "temperature",
             |pair| pair.refuse("temperature", None, 0), Seen::Moved, "route_away"),
        case("suspended after a disproof", direct, "temperature", |pair| {
            pair.refuse("temperature", None, 1);
            let verdict = pair.verdict_key("temperature");
            let canaries = pair.router.field_verdicts().canaries();
            let incarnation = canaries.snapshot(&verdict).expect("planted").incarnation;
            canaries
                .claim_due_canary(&verdict, incarnation)
                .expect("claimable")
                .settle(crate::field_canary::CanaryOutcome::Regressed);
        }, Seen::Moved, "route_away"),
        case("a usable limit", direct, "max_tokens",
             |pair| pair.refuse("max_tokens", Some(VerdictValue::Ceiling(CEILING)), 1),
             Seen::Adjusted, "adjust"),
        case("no stored limit", direct, "max_tokens",
             |pair| pair.refuse("max_tokens", None, 1), Seen::Moved, "route_away"),
        case("a limit below the floor", direct, "max_tokens",
             |pair| pair.refuse("max_tokens", Some(VerdictValue::Ceiling(1000)), 1),
             Seen::Moved, "route_away"),
        case("a target on this machine", &local, "temperature", refused, Seen::Moved, "route_away"),
        case("a forwarded credential", &forwarded, "temperature", refused, Seen::Moved, "route_away"),
        case("forced for the entry", &force("p0"), "temperature", refused, Seen::AsAsked, "allow"),
        case("forced for this nickname", &force("p0:m0"), "temperature", refused,
             Seen::AsAsked, "allow"),
        case("forced for another nickname", &force("p0:other"), "temperature", refused,
             Seen::Adjusted, "adjust"),
        case("lapsed", direct, "temperature", |pair| {
            pair.refuse("temperature", None, 1);
            assert!(pair.router.learned_registry().expire_keyed(
                pair.lane,
                &key("temperature"),
                ANTHROPIC_API_KIND,
                std::time::Instant::now(),
            ));
        }, Seen::AsAsked, "reprobe"),
    ];
    for Case {
        name,
        entry,
        path,
        arrange,
        did,
        shown,
    } in cases
    {
        // Arrange
        let mut pair = Pair::with_first(Egress::Anthropic, accept, &entry);
        arrange(&mut pair);
        let mut req = warm_req();
        req.max_tokens = Some(64_000);
        req.routectl_internal.forwarded_bearer =
            Some(routectl_core::schema::ForwardedBearer::new("t".into()));

        // Act
        let word = shown_action(&pair, "m0", path);
        let happened = seen(&pair, req, |body| carries(path, body)).await;

        // Assert
        assert_eq!((happened, word), (did, shown), "{name}");
    }
}

/// One lane, two nicknames: an override forcing the field for one of them
/// leaves the other's shown repair alone.
#[test]
fn an_override_for_one_nickname_leaves_the_others_shown_action() {
    let pair = Pair::on(
        Egress::Anthropic,
        accept,
        &format!(
            "[capability.overrides.\"p0:m0\"]\nforce_supported = [\"{}\"]\n",
            key("temperature")
        ),
    );
    pair.refuse("temperature", None, 1);

    let shown = ["m0", "other"].map(|nickname| shown_action(&pair, nickname, "temperature"));

    assert_eq!(shown, ["allow", "adjust"]);
}

fn one_call_req() -> ChatRequest {
    let mut req = compat_req(&[]);
    req.tools = Some(vec![
        serde_json::from_value(json!({"name": "f", "input_schema": {"type": "object"}}))
            .expect("a tool definition"),
    ]);
    req.provider_extras = Some(json!({ ONE_CALL: false }));
    req
}

const MEMBER: &str = "messages.content.caller";

fn member_req() -> ChatRequest {
    let mut req = crate::router::field_repair::generic_tests::caller_req();
    req.model = ALIAS.into();
    req
}

fn carries_member(body: &serde_json::Value) -> bool {
    body.pointer("/messages/1/content/0/caller").is_some()
}

fn refuse_member(body: &serde_json::Value, _: usize) -> Option<Error> {
    carries_member(body)
        .then(|| anthropic_rejection("messages.1.content.0.caller: Extra inputs are not permitted"))
}

/// The keys that never order a chain: the one-call choice and a client member
/// no row names. The field leaves the request before sending or after a
/// refusal, so `adjust` holds without a confirmation, without durable writes
/// and on a target on this machine. It does not hold where nothing is repaired:
/// an entry that now sends the client's own credential, and a stored key this
/// build knows no repair for. There the field goes out as asked: `none`.
///
/// Mutation check: answer `Adjust` for every key outside the table -> red on
/// both forwarded rows and on the unknown key.
#[tokio::test]
async fn a_key_that_never_orders_a_chain_shows_adjust_only_where_it_is_repaired() {
    type Arrange = fn(&mut Pair);
    let as_is: Arrange = |_| {};
    let not_durable: Arrange = |pair| pair.router.capability_health = None;
    let forwarded = |entry: &str| {
        entry
            .replace("literal:k", "forwarded")
            .replace("x-api-key", "bearer")
    };
    let local = |entry: &str| {
        entry
            .replace("https://api.anthropic.com", "http://127.0.0.1:9/v1")
            .replace("https://example.test", "http://127.0.0.1:9")
    };
    for (path, egress, refusing) in [
        (ONE_CALL, Egress::OpenAiCompat, refuse_one_call as Respond),
        (MEMBER, Egress::Anthropic, refuse_member as Respond),
    ] {
        let entry = direct_toml(egress);
        let off = format!("{entry}[capability]\nenabled = false\n");
        let cases: [(&str, String, u32, Respond, Arrange, Seen, &str); 6] = [
            (
                "confirmed",
                entry.into(),
                1,
                refusing,
                as_is,
                Seen::Adjusted,
                "adjust",
            ),
            (
                "unconfirmed",
                entry.into(),
                0,
                refusing,
                as_is,
                Seen::Adjusted,
                "adjust",
            ),
            (
                "writes not durable",
                entry.into(),
                1,
                refusing,
                not_durable,
                Seen::Adjusted,
                "adjust",
            ),
            (
                "on this machine",
                local(entry),
                1,
                refusing,
                as_is,
                Seen::Adjusted,
                "adjust",
            ),
            (
                "a forwarded credential",
                forwarded(entry),
                1,
                accept,
                as_is,
                Seen::AsAsked,
                "none",
            ),
            ("learning off", off, 1, accept, as_is, Seen::AsAsked, "none"),
        ];
        for (name, entry, confirmations, respond, arrange, did, shown) in cases {
            // Arrange
            let mut pair = Pair::with_first(egress, respond, &entry);
            pair.refuse(path, None, confirmations);
            arrange(&mut pair);
            let (mut req, carries): (ChatRequest, fn(&serde_json::Value) -> bool) =
                if path == ONE_CALL {
                    (one_call_req(), |body| body.get(ONE_CALL).is_some())
                } else {
                    (member_req(), carries_member)
                };
            req.routectl_internal.forwarded_bearer =
                Some(routectl_core::schema::ForwardedBearer::new("t".into()));

            // Act
            let word = shown_action(&pair, "m0", path);
            let happened = seen(&pair, req, carries).await;

            // Assert
            assert_eq!((happened, word), (did, shown), "{path}: {name}");
        }
    }

    // A stored key from a build with a wider table: `stop` is a member this
    // build models, so no row and no member repair names it.
    let pair = Pair::new(Egress::Anthropic, accept);
    pair.refuse("stop_sequences", None, 1);
    let word = shown_action(&pair, "m0", "stop_sequences");
    let happened = seen(&pair, anthropic_req(1024, true), |body| {
        body.get("stop_sequences").is_some()
    })
    .await;
    assert_eq!((happened, word), (Seen::AsAsked, "none"), "an unknown key");
}
