//! Operator extras added and rewritten inside one map: a refusal undoes the
//! one it names, whether or not the map's keys render, and never another.
//! `tags` and `metadata` render their keys masked, so both edits read alike
//! there; `opts` renders them.

use routectl_core::wire_check::{DeclaredEdit, EditKind, EditSite, RejectionProvenance, WirePath};

use super::super::MatchedEdit;
use super::*;

const MAPS: [&str; 3] = ["tags", "opts", "metadata"];
const OPERATOR_SITE: &str = "operator_payload_extras";
/// `op_key` and `op_two` are added, `b` is rewritten over the client's 1.
const ADDED: &str = "op_key = \"v\"";
const REWRITTEN: &str = "b = 2";
const ADDED_AND_REWRITTEN: &str = "op_key = \"v\", b = 2";
const TWO_ADDED_AND_REWRITTEN: &str = "op_key = \"v\", op_two = \"v\", b = 2";
/// A key of the map only the egress writes.
const STRAY_KEY: &str = "stray";

/// The client's map, on its canonical and its wire body.
fn client_map_request(map: &str) -> ChatRequest {
    request_with(
        IngressDialect::Anthropic,
        &json!({map: {"b": 1, "own": "c"}}),
        true,
    )
}

/// The map `req` carries, with its name.
fn carried_map(req: &ChatRequest) -> (&'static str, &Value) {
    let extras = req.provider_extras.as_ref().expect("extras");
    MAPS.into_iter()
        .find_map(|map| extras.get(map).map(|value| (map, value)))
        .expect("one of the maps")
}

/// Refuse the value of `key` while the map holds `value` there.
fn refuse_while(req: &ChatRequest, key: &str, value: &Value) -> Result<()> {
    let (map, members) = carried_map(req);
    if members.get(key) == Some(value) {
        return Err(value_rejection(&format!("{map}.{key}")));
    }
    Ok(())
}

fn refuse_added(req: &ChatRequest) -> Result<()> {
    refuse_while(req, OP_KEY, &json!("v"))
}

fn refuse_rewritten(req: &ChatRequest) -> Result<()> {
    refuse_while(req, "b", &json!(2))
}

fn refuse_added_then_rewritten(req: &ChatRequest) -> Result<()> {
    refuse_added(req)?;
    refuse_rewritten(req)
}

fn refuse_own(req: &ChatRequest) -> Result<()> {
    refuse_key(req, "own")
}

fn refuse_key(req: &ChatRequest, key: &str) -> Result<()> {
    let (map, _) = carried_map(req);
    Err(rejection(&format!("{map}.{key}")))
}

/// A faithful body with one more key in the map, declared by nobody.
fn with_stray_key(req: &ChatRequest, client: Value) -> Value {
    let mut body = faithful(req, client);
    let (map, _) = carried_map(req);
    body[map][STRAY_KEY] = json!("s");
    body
}

/// How `key` of `map` renders in a warning.
fn rendered(map: &str, key: &str) -> String {
    let key = if map == "opts" { key } else { "*" };
    format!("/{map}/{key}")
}

fn operator_block(map: &str, extras: &str) -> String {
    format!("{ANTHROPIC}payload_extras = {{ {map} = {{ {extras} }} }}\n")
}

fn warning(map: &str, key: &str, site: &str) -> (String, String, String) {
    (ANTHROPIC_LANE.into(), rendered(map, key), site.into())
}

#[tokio::test]
async fn a_refused_operator_extra_is_undone_alone_beside_another_in_the_same_map() {
    let both = json!({"b": 2, "own": "c", "op_key": "v"});
    let rows: [(&str, &str, Answer, &str, &str, Value, Value); 5] = [
        (
            "added, alone",
            ADDED,
            refuse_added,
            OP_KEY,
            "routectl_added",
            json!({"b": 1, "own": "c", "op_key": "v"}),
            json!({"b": 1, "own": "c"}),
        ),
        (
            "added, beside a rewritten one",
            ADDED_AND_REWRITTEN,
            refuse_added,
            OP_KEY,
            "routectl_added",
            both.clone(),
            json!({"b": 2, "own": "c"}),
        ),
        (
            "rewritten, alone",
            REWRITTEN,
            refuse_rewritten,
            "b",
            "client_changed",
            json!({"b": 2, "own": "c"}),
            json!({"b": 1, "own": "c"}),
        ),
        (
            "rewritten, beside an added one",
            ADDED_AND_REWRITTEN,
            refuse_rewritten,
            "b",
            "client_changed",
            both,
            json!({"b": 1, "own": "c", "op_key": "v"}),
        ),
        (
            "added, beside another added and a rewritten one",
            TWO_ADDED_AND_REWRITTEN,
            refuse_added,
            OP_KEY,
            "routectl_added",
            json!({"b": 2, "own": "c", "op_key": "v", "op_two": "v"}),
            json!({"b": 2, "own": "c", "op_two": "v"}),
        ),
    ];
    for surface in SURFACES {
        for map in MAPS {
            for (case, extras, answer, key, provenance, first, second) in &rows {
                let name = format!("{surface:?} {map} {case}");
                let provider = ScriptedProvider::new(Some(faithful), *answer);
                let router = router(
                    &operator_block(map, extras),
                    false,
                    &[Arc::clone(&provider)],
                );

                let outcome = dispatch(&router, surface, client_map_request(map)).await;

                let sent: Vec<Value> = provider
                    .sent
                    .lock()
                    .iter()
                    .map(|body| body[map].clone())
                    .collect();
                assert_eq!(sent, [first.clone(), second.clone()], "{name}: sent");
                assert!(outcome.served, "{name}: served");
                assert_eq!(
                    rejections(&router.wire_check_snapshot()),
                    [(*provenance, FieldRepairOutcome::Repaired)],
                    "{name}"
                );
                assert_eq!(
                    warned(&outcome.events),
                    [warning(map, key, OPERATOR_SITE)],
                    "{name}"
                );
                assert_nothing_learned(&router, &outcome, &name);
            }
        }
    }
}

/// The extra still on the retry stays declared: its refusal is laid to the
/// operator, and with the target's one revert spent the request fails.
#[tokio::test]
async fn the_extra_left_on_the_retry_stays_laid_to_the_operator() {
    for surface in SURFACES {
        for map in MAPS {
            let name = format!("{surface:?} {map}");
            let provider = ScriptedProvider::new(Some(faithful), refuse_added_then_rewritten);
            let router = router(
                &operator_block(map, ADDED_AND_REWRITTEN),
                false,
                &[Arc::clone(&provider)],
            );

            let outcome = dispatch(&router, surface, client_map_request(map)).await;

            assert_eq!(provider.calls(), 2, "{name}: re-sent once");
            assert!(!outcome.served, "{name}");
            assert_eq!(
                rejections(&router.wire_check_snapshot()),
                [
                    ("routectl_added", FieldRepairOutcome::Unrepaired),
                    ("client_changed", FieldRepairOutcome::Unrepaired),
                ],
                "{name}"
            );
            let mut sites = warned(&outcome.events);
            sites.dedup();
            assert!(
                sites.iter().all(|(_, _, site)| site == OPERATOR_SITE),
                "{name}: {sites:?}"
            );
            assert_nothing_learned(&router, &outcome, &name);
        }
    }
}

/// A key of the map no operator extra put there is never undone, and none of
/// the operator's extras is undone in its place.
#[tokio::test]
async fn a_refused_key_the_operator_did_not_write_undoes_nothing() {
    let rows: [(&str, Shape, Answer, &str); 3] = [
        ("the client's own", faithful, refuse_own, "client_unchanged"),
        (
            "one the body lacks",
            faithful,
            |req| refuse_key(req, "absent"),
            "unlocalized",
        ),
        (
            "one only the egress wrote",
            with_stray_key,
            |req| refuse_key(req, STRAY_KEY),
            "routectl_added",
        ),
    ];
    for surface in SURFACES {
        for map in MAPS {
            for (case, shape, answer, provenance) in rows {
                let name = format!("{surface:?} {map} {case}");
                let provider = ScriptedProvider::new(Some(shape), answer);
                let router = router(
                    &operator_block(map, ADDED_AND_REWRITTEN),
                    false,
                    &[Arc::clone(&provider)],
                );

                let outcome = dispatch(&router, surface, client_map_request(map)).await;

                assert_eq!(provider.calls(), 1, "{name}: not re-sent");
                assert!(!outcome.served, "{name}");
                assert_eq!(
                    rejections(&router.wire_check_snapshot()),
                    [(provenance, FieldRepairOutcome::Unrepaired)],
                    "{name}"
                );
                let site = if map == "opts" {
                    "undeclared"
                } else {
                    OPERATOR_SITE
                };
                let expected =
                    (provenance == "routectl_added").then(|| warning(map, STRAY_KEY, site));
                assert_eq!(
                    warned(&outcome.events),
                    expected.into_iter().collect::<Vec<_>>(),
                    "{name}"
                );
                assert_nothing_learned(&router, &outcome, &name);
            }
        }
    }
}

/// The config's value is read off the request, not off the declarations, so one
/// more declared edit at its place does not keep it from being undone.
#[tokio::test]
async fn an_operator_extra_is_undone_whatever_else_is_declared_at_its_place() {
    for surface in SURFACES {
        for map in MAPS {
            for extras in [ADDED, ADDED_AND_REWRITTEN] {
                let name = format!("{surface:?} {map} {extras}");
                let other = DeclaredEdit::new(
                    EditSite::DialectFieldStrip,
                    rendered(map, OP_KEY),
                    EditKind::Add,
                )
                .expect("a matchable pattern");
                let provider = ScriptedProvider::declaring(faithful, refuse_added, other);
                let router = router(
                    &operator_block(map, extras),
                    false,
                    &[Arc::clone(&provider)],
                );

                let outcome = dispatch(&router, surface, client_map_request(map)).await;

                assert_eq!(provider.calls(), 2, "{name}: re-sent once");
                assert!(outcome.served, "{name}");
                assert_eq!(
                    warned(&outcome.events),
                    [warning(map, OP_KEY, "conflict")],
                    "{name}"
                );
                assert_nothing_learned(&router, &outcome, &name);
            }
        }
    }
}

#[tokio::test]
async fn a_refused_operator_extra_is_undone_alone_in_a_token_count() {
    for map in MAPS {
        let provider = ScriptedProvider::new(Some(faithful), refuse_added);
        let router = router(
            &operator_block(map, ADDED_AND_REWRITTEN),
            false,
            &[Arc::clone(&provider)],
        );

        let counted = router.count_tokens(client_map_request(map)).await;

        assert!(counted.is_ok(), "{map}: {counted:?}");
        let sent = provider.sent.lock().clone();
        assert_eq!(sent.len(), 2, "{map}: re-counted once");
        assert_eq!(sent[1][map], json!({"b": 2, "own": "c"}), "{map}");
    }
}

/// Which declaration a refused path is laid to when several read alike.
#[test]
fn declarations_that_read_alike_are_told_apart_by_provenance() {
    use EditSite::{DialectFieldStrip as Strip, OperatorPayloadExtras as Extras};
    use RejectionProvenance::{ClientChanged, ClientUnchanged, RoutectlAdded};
    let edit = |site, kind| DeclaredEdit::new(site, "/tags/*", kind).expect("a matchable pattern");
    let add = edit(Extras, EditKind::Add);
    let rewrite = edit(Extras, EditKind::Rewrite);
    let foreign = edit(Strip, EditKind::Add);
    let scalar = DeclaredEdit::scalar_rewrite(Extras, "/tags/*").expect("a matchable pattern");
    let one = |edit: &DeclaredEdit| MatchedEdit::One(edit.clone());
    let both = [rewrite.clone(), add.clone()];
    let rows = [
        ("added", both.to_vec(), RoutectlAdded, one(&add)),
        ("changed", both.to_vec(), ClientChanged, one(&rewrite)),
        (
            "neither",
            both.to_vec(),
            ClientUnchanged,
            MatchedEdit::Conflict(vec![Extras]),
        ),
        (
            "two added and one rewritten",
            vec![add.clone(), rewrite.clone(), add.clone()],
            RoutectlAdded,
            one(&add),
        ),
        ("one kind only", vec![add.clone()], ClientChanged, one(&add)),
        (
            "another site beside both",
            vec![add.clone(), rewrite.clone(), foreign.clone()],
            RoutectlAdded,
            MatchedEdit::Conflict(vec![Extras, Strip]),
        ),
        (
            "another site beside the rewritten one",
            vec![rewrite.clone(), foreign],
            ClientChanged,
            MatchedEdit::Conflict(vec![Extras, Strip]),
        ),
        (
            "a scalar rewrite explains no rejection",
            vec![add.clone(), scalar],
            ClientChanged,
            one(&add),
        ),
    ];
    let path = WirePath::from_segments(["tags", "any"]);
    for (name, edits, provenance, expected) in rows {
        let matched = MatchedEdit::among(&edits, &path, provenance);

        assert_eq!(matched, expected, "{name}");
        if edits.iter().all(|edit| edit.site() == Extras) {
            assert!(matched.made_only_at(&[Extras]), "{name}");
            assert!(!matched.made_only_at(&[Strip]), "{name}");
        }
    }
}
